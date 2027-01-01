//! The timeline's editing commands through the real interface, on media that only exists by name (nothing here
//! needs its picture or sound).

use eframe::egui::{self, Key, Modifiers};

use super::tests::Rig;
use super::{Media, Page};
use crate::mf::Info;
use crate::timeline::{Clip, ClipRef, Kind, SEC};

/// Pool: 0 and 1 have picture and sound (10 s), 2 is a minute of music, 3 a photo.
fn rig(name: &str) -> Rig {
    let mut r = Rig::new(&std::env::temp_dir().join("rustcut-test").join(format!("edit-{name}")));
    for (name, width, secs, has_audio) in [("one", 1920, 10, true), ("two", 1920, 10, true), ("music", 0, 60, true), ("photo", 1920, 3600, false)] {
        let info = Info { width, height: width * 9 / 16, fps: (30, 1), duration: secs * SEC, has_audio, still: name == "photo" };
        r.app.media.push(Media { path: format!("no-such-{name}").into(), name: name.into(), bin: 0, info, meta: Default::default(), thumb: None, thumb_px: None, offline: true });
    }
    r.app.page = Page::Edit;
    r.app.prefs.animations = false;
    r.step(vec![]);
    r
}

/// Lay seconds `a..b` of a pool item at `at` on V`v` and A`a`.
fn put(r: &mut Rig, media: usize, at: i64, src: (i64, i64), v: usize, a: usize) {
    assert!(r.app.place_media(media, src.0 * SEC, src.1 * SEC, at * SEC, false, Some(v), Some(a)), "{}", r.app.status);
}

/// Scroll the inspector down until `text` shows.
fn scroll_to(r: &mut Rig, text: &str) {
    for _ in 0..30 {
        if !r.find_all(text).is_empty() {
            return;
        }
        wheel(r, Modifiers::NONE, egui::pos2(1500.0, 400.0), -60.0);
    }
    panic!("no {text:?} in the inspector");
}

/// Type a value into the inspector, where `was` is shown beside `name`.
fn type_in(r: &mut Rig, name: &str, was: &str, new: &str) {
    scroll_to(r, name);
    let y = r.find(name).y;
    if y > 400.0 {
        wheel(r, Modifiers::NONE, egui::pos2(1500.0, 400.0), 300.0 - y); // its value may still be under the edge
    }
    let label = r.find(name);
    let at = r.find_all(was).into_iter().filter(|p| p.x > label.x && (p.y - label.y).abs() < 8.0).min_by(|a, b| a.x.total_cmp(&b.x));
    let at = at.unwrap_or_else(|| panic!("{name} doesn't say {was}"));
    r.drag(at, at);
    key(r, Key::A, Modifiers::COMMAND);
    r.step(vec![egui::Event::Text(new.into())]);
    key(r, Key::Enter, Modifiers::NONE);
    r.step(vec![]);
}

/// A track's clips: pool item, start and end in seconds.
fn row(r: &Rig, kind: Kind, track: usize) -> Vec<(usize, f64, f64)> {
    let s = |t: i64| (t as f64 / SEC as f64 * 1000.0).round() / 1000.0;
    r.app.timeline.tracks(kind)[track].clips.iter().map(|c| (c.media, s(c.start), s(c.end()))).collect()
}

fn key(r: &mut Rig, key: Key, modifiers: Modifiers) {
    r.step(vec![egui::Event::ModifiersChanged(modifiers), egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
    r.step(vec![egui::Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers }, egui::Event::ModifiersChanged(Modifiers::NONE)]);
}

/// Several commits that belong together are one undo step, with an empty history and a full one alike.
#[test]
fn grouped_edits_are_one_undo_step() {
    let mut r = rig("steps");
    for full in [false, true] {
        r.app.timeline = Default::default();
        put(&mut r, 0, 0, (0, 5), 0, 0);
        put(&mut r, 1, 5, (0, 5), 0, 0);
        r.app.undo.clear();
        for i in 0..if full { 250 } else { 0 } {
            r.app.timeline.mark_in = Some(i);
            let mut before = r.app.timeline.clone();
            before.mark_in = None;
            r.app.commit(before);
        }
        r.app.selection.clear();
        r.app.timeline_mon.playhead = 5 * SEC;
        let was = r.app.timeline.clone();
        r.app.add_transition(&[Kind::Video, Kind::Audio]);
        assert!(r.app.timeline.audio[0].clips[1].trans_in.is_some());
        r.app.undo();
        assert_eq!(r.app.timeline, was, "full: {full}");
    }
}

/// Marks are undo steps of their own, and don't come back with a later edit's undo.
#[test]
fn marks_are_undone_by_themselves() {
    let mut r = rig("marks");
    put(&mut r, 0, 0, (0, 5), 0, 0);
    r.app.timeline_mon.playhead = SEC;
    key(&mut r, Key::I, Modifiers::NONE);
    r.app.split_at(2 * SEC);
    r.app.undo();
    assert_eq!((r.app.timeline.mark_in, row(&r, Kind::Video, 0).len()), (Some(SEC), 1));
    r.app.undo();
    assert_eq!(r.app.timeline.mark_in, None);
}

/// Auto Select: the header's button, and what commands without a selection leave alone.
#[test]
fn auto_select_keeps_tracks_out_of_ripples() {
    let mut r = rig("auto");
    put(&mut r, 0, 0, (0, 5), 0, 0);
    put(&mut r, 1, 5, (0, 5), 0, 0);
    put(&mut r, 3, 6, (0, 2), 1, 0);
    put(&mut r, 2, 0, (0, 20), 0, 1);
    r.app.selection.clear();
    r.step(vec![]);
    // The button is third on the header's line, after the track's number and lock.
    let at = |r: &mut Rig, name: &str| r.find(name) + egui::vec2(32.0 + 26.0 + 11.0, 0.0);
    let v2 = at(&mut r, "V2");
    r.drag(v2, v2);
    assert!(r.app.timeline.video[1].no_auto && !r.app.timeline.video[0].no_auto);
    r.app.undo();
    assert!(!r.app.timeline.video[1].no_auto);

    // Trim to the playhead: the lowest clip, with the title over the next one following.
    r.app.timeline_mon.playhead = 2 * SEC;
    key(&mut r, Key::Q, Modifiers::NONE);
    assert_eq!((row(&r, Kind::Video, 0), row(&r, Kind::Video, 1)), (vec![(0, 0.0, 3.0), (1, 3.0, 8.0)], vec![(3, 4.0, 6.0)]));
    assert_eq!((row(&r, Kind::Audio, 1), r.app.timeline_mon.playhead), (vec![(2, 0.0, 20.0)], 0), "the music plays on");
    r.app.undo();

    // Split: everything at the playhead but the track that's off; with a clip selected there, just that.
    r.app.timeline.audio[1].no_auto = true;
    r.app.split_at(7 * SEC);
    assert_eq!([row(&r, Kind::Video, 0).len(), row(&r, Kind::Video, 1).len(), row(&r, Kind::Audio, 1).len()], [3, 2, 1]);
    r.app.undo();
    r.app.selection = vec![ClipRef { kind: Kind::Video, track: 1, start: 6 * SEC }];
    r.app.split_at(7 * SEC);
    assert_eq!([row(&r, Kind::Video, 0).len(), row(&r, Kind::Video, 1).len()], [2, 2]);

    // It's kept with the project, and older projects have it on.
    let saved = serde_json::to_string(&r.app.timeline).unwrap();
    assert_eq!(serde_json::from_str::<crate::timeline::Timeline>(&saved).unwrap(), r.app.timeline);
    let old = serde_json::from_str::<crate::timeline::Track>(r#"{"clips":[]}"#).unwrap();
    assert!(old.auto() && !saved.contains(r#""no_auto":false"#));
}

/// Selecting, marking and moving the playhead from the keyboard.
#[test]
fn keys_select_mark_and_move() {
    const ALT: Modifiers = Modifiers::ALT;
    const SHIFT: Modifiers = Modifiers::SHIFT;
    let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
    let mut r = rig("keys");
    put(&mut r, 0, 0, (0, 4), 0, 0);
    put(&mut r, 1, 6, (0, 4), 0, 0);
    put(&mut r, 3, 7, (0, 2), 1, 0);
    let at = |r: &mut Rig, f: i64| r.app.timeline_mon.playhead = r.app.fps().time_of(f);
    let now = |r: &Rig| r.app.fps().frame_of(r.app.timeline_mon.playhead);
    let marks = |r: &Rig| (r.app.timeline.mark_in, r.app.timeline.mark_out);

    key(&mut r, Key::A, ctrl);
    assert_eq!(r.app.selection.len(), 5);
    key(&mut r, Key::A, ctrl | SHIFT);
    assert!(r.app.selection.is_empty());
    at(&mut r, 240);
    key(&mut r, Key::V, SHIFT);
    assert_eq!(r.app.selection, [ClipRef { kind: Kind::Video, track: 1, start: 7 * SEC }], "what's seen there");
    key(&mut r, Key::A, SHIFT);
    assert_eq!(marks(&r), (Some(7 * SEC), Some(9 * SEC)));
    key(&mut r, Key::X, Modifiers::NONE);
    assert_eq!(marks(&r), (Some(6 * SEC), Some(10 * SEC)), "the lowest clip there");
    key(&mut r, Key::O, SHIFT);
    assert_eq!(now(&r), 299);
    key(&mut r, Key::O, Modifiers::NONE);
    assert_eq!(marks(&r).1, Some(10 * SEC), "going to Out and marking it changes nothing");
    key(&mut r, Key::I, SHIFT);
    assert_eq!(now(&r), 180);
    key(&mut r, Key::I, ALT);
    assert_eq!(marks(&r), (None, Some(10 * SEC)));
    key(&mut r, Key::O, ALT);
    assert_eq!(marks(&r), (None, None));
    at(&mut r, 150);
    key(&mut r, Key::X, Modifiers::NONE);
    assert_eq!(marks(&r), (Some(4 * SEC), Some(6 * SEC)), "a gap");

    // The playhead: seconds, a clip's ends, and only clips count as edits.
    key(&mut r, Key::ArrowRight, SHIFT);
    assert_eq!(now(&r), 180);
    key(&mut r, Key::ArrowLeft, SHIFT);
    assert_eq!(now(&r), 150);
    r.app.timeline.add_marker(5 * SEC + SEC / 2);
    key(&mut r, Key::ArrowDown, Modifiers::NONE);
    assert_eq!(now(&r), 180);
    at(&mut r, 190);
    key(&mut r, Key::Quote, Modifiers::NONE);
    assert_eq!(now(&r), 299);
    r.app.selection.clear();
    key(&mut r, Key::Semicolon, Modifiers::NONE);
    assert_eq!(now(&r), 180);

    // Y: this track from the playhead on; Alt+Y: all of them.
    key(&mut r, Key::Y, Modifiers::NONE);
    assert_eq!(r.app.selection, [ClipRef { kind: Kind::Video, track: 0, start: 6 * SEC }]);
    key(&mut r, Key::Y, ALT);
    assert_eq!(r.app.selection.len(), 3);

    // Five frames, as the key arrives with Shift held, and a track up and down again.
    r.app.selection = vec![ClipRef { kind: Kind::Video, track: 0, start: 6 * SEC }];
    key(&mut r, Key::Period, SHIFT);
    assert_eq!(r.app.timeline.video[0].clips[1].start, r.app.fps().time_of(185));
    key(&mut r, Key::Comma, SHIFT);
    let was = r.app.timeline.clone();
    r.app.timeline.video[1].clips.clear();
    key(&mut r, Key::ArrowUp, ALT);
    assert_eq!((row(&r, Kind::Video, 1), row(&r, Kind::Audio, 0).len()), (vec![(1, 6.0, 10.0)], 2), "the picture moves, its sound stays");
    key(&mut r, Key::ArrowDown, ALT);
    assert_eq!(row(&r, Kind::Video, 0), row(&r, Kind::Audio, 0));
    r.app.timeline = was;

    // Zoom keeps the playhead where it is, and the interface its size.
    (r.app.pps, r.app.scroll) = (40.0, 0.0);
    at(&mut r, 180);
    key(&mut r, Key::Equals, ctrl);
    assert_eq!(r.ctx().zoom_factor(), 1.0);
    assert!((r.app.pps - 56.0).abs() < 0.01 && ((6.0 - r.app.scroll) * r.app.pps - 240.0).abs() < 0.01, "{} {}", r.app.pps, r.app.scroll);
    key(&mut r, Key::Minus, ctrl);
    assert!((r.app.pps - 40.0).abs() < 0.01 && r.app.scroll < 0.01);
}

/// Play In to Out stops on the last marked frame, Play Around comes back to where it began.
#[test]
fn a_range_plays_and_stops() {
    let mut r = rig("range");
    put(&mut r, 0, 0, (0, 4), 0, 0);
    let fps = r.app.fps();
    (r.app.timeline.mark_in, r.app.timeline.mark_out) = (Some(SEC), Some(fps.time_of(36)));
    let run = |r: &mut Rig| {
        let t0 = std::time::Instant::now();
        while r.app.timeline_mon.is_playing() {
            assert!(t0.elapsed().as_secs() < 15, "it never stopped");
            std::thread::sleep(std::time::Duration::from_millis(5));
            r.step(vec![]);
        }
    };
    key(&mut r, Key::Slash, Modifiers::ALT);
    assert!(r.app.timeline_mon.is_playing() || r.app.timeline_mon.playhead == fps.time_of(35));
    run(&mut r);
    assert_eq!(fps.frame_of(r.app.timeline_mon.playhead), 35);
    r.app.timeline_mon.playhead = fps.time_of(1);
    key(&mut r, Key::Slash, Modifiers::NONE);
    assert!(r.app.timeline_mon.is_playing());
    run(&mut r);
    assert_eq!(fps.frame_of(r.app.timeline_mon.playhead), 1);
}

/// A click between two clips selects the gap, another lets it go; Delete closes it as one step.
#[test]
fn gaps_are_clicked_and_closed() {
    let mut r = rig("gaps");
    put(&mut r, 0, 1, (0, 3), 0, 0);
    put(&mut r, 1, 6, (0, 3), 0, 0);
    r.app.selection.clear();
    (r.app.pps, r.app.scroll) = (60.0, 0.0);
    r.step(vec![]);
    let at = egui::pos2(super::edit::header_w(1600.0) + 5.0 * 60.0, r.find("V1").y);
    r.drag(at, at);
    assert_eq!(r.app.gap(), Some((Kind::Video, 0, 4 * SEC, 6 * SEC)));
    r.drag(at, at);
    assert_eq!(r.app.gap(), None);
    r.drag(at, at + egui::vec2(150.0, 0.0));
    assert!(r.app.gap().is_none() && r.app.selection.len() == 1, "a box picks clips");
    r.drag(at, at);
    key(&mut r, Key::Delete, Modifiers::NONE);
    assert_eq!((row(&r, Kind::Video, 0), row(&r, Kind::Audio, 0)), (vec![(0, 1.0, 4.0), (1, 4.0, 7.0)], vec![(0, 1.0, 4.0), (1, 4.0, 7.0)]));
    assert_eq!(r.app.gap(), None);
    r.app.undo();
    r.app.timeline_mon.playhead = 5 * SEC;
    key(&mut r, Key::V, Modifiers::SHIFT);
    assert_eq!(r.app.gap(), Some((Kind::Video, 0, 4 * SEC, 6 * SEC)));
    key(&mut r, Key::Semicolon, Modifiers::CTRL | Modifiers::COMMAND | Modifiers::ALT);
    assert_eq!(r.app.timeline_mon.playhead, 4 * SEC);
    let ctx = egui::Context::default();
    r.app.run_action("close_gaps", &ctx);
    assert_eq!(row(&r, Kind::Video, 0), [(0, 0.0, 3.0), (1, 3.0, 6.0)]);
}

/// Where a second of the timeline is on screen, with `pps` 60 and nothing scrolled.
fn x(secs: f32) -> f32 {
    super::edit::header_w(1600.0) + secs * 60.0
}

/// Drag with these keys held from before the press until after the release.
fn drag_held(r: &mut Rig, m: Modifiers, from: egui::Pos2, to: egui::Pos2) {
    r.step(vec![egui::Event::ModifiersChanged(m)]);
    r.drag(from, to);
    r.step(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
}

#[test]
fn alt_drag_copies_and_shift_drag_keeps_the_time() {
    let mut r = rig("copy");
    (r.app.pps, r.app.scroll, r.app.prefs.snapping) = (60.0, 0.0, false);
    put(&mut r, 0, 0, (0, 3), 0, 0);
    put(&mut r, 3, 12, (0, 1), 1, 0);
    r.app.selection.clear();
    r.step(vec![]);
    let (v1, v2) = (egui::pos2(x(1.5), r.find("V1").y), r.find("V2").y);
    let right = |s: f32| v1 + egui::vec2(s * 60.0, 0.0);

    // Selected with its sound: both are copied, linked to each other and not to the originals. One undo step.
    r.drag(v1, v1);
    drag_held(&mut r, Modifiers::ALT, v1, right(5.0));
    let both = vec![(0, 0.0, 3.0), (0, 5.0, 8.0)];
    assert_eq!((row(&r, Kind::Video, 0), row(&r, Kind::Audio, 0)), (both.clone(), both.clone()));
    let link = |k: Kind, i: usize| r.app.timeline.tracks(k)[0].clips[i].link;
    assert!(link(Kind::Video, 1) == link(Kind::Audio, 1) && link(Kind::Video, 1) != link(Kind::Video, 0) && r.app.selection.len() == 2);
    r.app.undo();
    assert_eq!(row(&r, Kind::Video, 0).len(), 1);

    // Alt+click still picks one half; not selected before, only that half is copied.
    r.drag(v1, v1);
    drag_held(&mut r, Modifiers::ALT, v1, v1);
    assert_eq!((r.app.selection.len(), r.app.timeline.solo.0, row(&r, Kind::Video, 0).len()), (1, true, 1));
    r.app.selection.clear();
    r.app.timeline.solo.0 = false;
    drag_held(&mut r, Modifiers::ALT, v1, right(5.0));
    assert_eq!((row(&r, Kind::Video, 0), row(&r, Kind::Audio, 0).len(), r.app.timeline.video[0].clips[1].link), (both, 1, 0));
    r.app.undo();

    // Shift: only the track changes. With Alt as well: a copy of the picture right above it, the sound isn't doubled.
    r.app.selection.clear();
    r.app.timeline.solo.0 = false;
    let up = egui::pos2(v1.x + 200.0, v2);
    drag_held(&mut r, Modifiers::SHIFT, v1, up);
    assert_eq!((row(&r, Kind::Video, 1), row(&r, Kind::Video, 0).len()), (vec![(0, 0.0, 3.0), (3, 12.0, 13.0)], 0));
    r.app.undo();
    r.app.selection = vec![ClipRef { kind: Kind::Video, track: 0, start: 0 }];
    drag_held(&mut r, Modifiers::ALT | Modifiers::SHIFT, v1, up);
    assert_eq!((row(&r, Kind::Video, 1).len(), row(&r, Kind::Video, 0).len(), row(&r, Kind::Audio, 0).len()), (2, 1, 1));
    assert_eq!(r.app.timeline.video[0].clips[0].link, r.app.timeline.audio[0].clips[0].link);
}

/// Turn the mouse wheel over `p` with these keys held.
fn wheel(r: &mut Rig, modifiers: Modifiers, p: egui::Pos2, dy: f32) {
    r.step(vec![egui::Event::PointerMoved(p), egui::Event::ModifiersChanged(modifiers)]);
    r.step(vec![egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, dy), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers }]);
    for _ in 0..20 {
        r.step(vec![]);
    }
    r.step(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
}

/// Zoom to Fit goes there and back, Alt+wheel zooms around the pointer, and the selection can follow the playhead.
#[test]
fn zooming_and_following_the_playhead() {
    let mut r = rig("zoom");
    put(&mut r, 0, 0, (0, 10), 0, 0);
    put(&mut r, 1, 30, (0, 10), 0, 0);
    r.app.selection.clear();
    (r.app.pps, r.app.scroll) = (120.0, 0.0);
    r.step(vec![]);
    r.app.timeline_mon.playhead = 35 * SEC;
    key(&mut r, Key::Z, Modifiers::SHIFT);
    assert!(r.app.pps < 50.0 && r.app.scroll == 0.0);
    key(&mut r, Key::Z, Modifiers::SHIFT);
    let mid = r.app.scroll + r.app.tl_width as f64 / 2.0 / r.app.pps;
    assert!((r.app.pps - 120.0).abs() < 1e-6 && (mid - 35.0).abs() < 1e-3, "{} {mid}", r.app.pps);

    // Alt+wheel: what's under the pointer stays there.
    (r.app.pps, r.app.scroll) = (60.0, 10.0);
    let p = egui::pos2(x(5.0), r.find("V1").y);
    wheel(&mut r, Modifiers::ALT, p, 80.0);
    assert!(r.app.pps > 65.0 && (r.app.scroll + 300.0 / r.app.pps - 15.0).abs() < 1e-3, "{} {}", r.app.pps, r.app.scroll);

    let sel = |r: &Rig| r.app.selection.iter().map(|s| s.start / SEC).collect::<Vec<_>>();
    assert!(sel(&r).is_empty());
    r.app.prefs.follow_selection = true;
    r.step(vec![]);
    assert_eq!(sel(&r), [30]);
    r.app.timeline_mon.playhead = 20 * SEC;
    r.step(vec![]);
    assert!(sel(&r).is_empty());
    r.app.timeline_mon.playhead = 5 * SEC;
    r.step(vec![]);
    assert_eq!(sel(&r), [0]);
    r.app.selection = vec![ClipRef { kind: Kind::Video, track: 0, start: 30 * SEC }];
    r.step(vec![]);
    assert_eq!(sel(&r), [30], "a click elsewhere stays until the playhead moves");
}

/// Tracks keep their height and scroll when they don't fit; a border sizes one of them.
#[test]
fn tracks_are_sized_and_scrolled() {
    let mut r = rig("heights");
    (r.app.pps, r.app.scroll) = (60.0, 0.0);
    r.app.timeline.video.resize_with(12, Default::default);
    r.app.timeline.audio.resize_with(12, Default::default);
    put(&mut r, 2, 0, (0, 3), 0, 11);
    r.app.selection.clear();
    r.step(vec![]);
    let (v1, a1) = (r.find("V1"), r.find("A1"));
    let seen = |r: &mut Rig, p: egui::Pos2| {
        r.app.selection.clear();
        r.drag(p, p);
        r.app.selection.clone()
    };
    // Turning the wheel over the audio half moves it alone, down to its last track.
    wheel(&mut r, Modifiers::NONE, egui::pos2(x(5.0), a1.y), -5000.0);
    let a12 = r.find("A12");
    assert!(a12.y < 900.0 && r.find_all("A1").is_empty() && r.find("V1") == v1 && r.app.scroll == 0.0);
    assert_eq!(seen(&mut r, egui::pos2(x(1.0), a12.y + 8.0)), [ClipRef { kind: Kind::Audio, track: 11, start: 0 }]);
    // Scrolled behind the video half, a track can't be clicked.
    let clips = r.app.timeline.audio[11].clips.clone();
    r.app.timeline.audio.iter_mut().for_each(|t| t.clips = clips.clone());
    assert!(seen(&mut r, egui::pos2(x(1.0), v1.y + 8.0)).is_empty());
    // Dropping under the last track still makes a new one.
    let below = egui::pos2(x(6.0), a12.y - 13.5 + 70.0 * 0.6 + 12.0);

    r.step(vec![egui::Event::PointerMoved(below)]);
    egui::DragAndDrop::set_payload(r.ctx(), super::DragMedia(vec![2]));
    r.step(vec![egui::Event::PointerButton { pos: below, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
    assert_eq!(r.app.timeline.audio.len(), 13);
    r.app.undo();

    // One track by its border: one undo step, kept with the project. Shift+wheel sizes all of a kind.
    let t = &mut r.app.timeline;
    (t.video, t.audio) = (vec![Default::default(); 2], vec![Default::default(); 2]);

    r.step(vec![]);
    let k = (r.find("A2").y - r.find("A1").y) / 70.0;
    assert!((0.6..0.9).contains(&k), "standard heights give a little: {k}");
    r.app.prefs.track_h = Some([50.0, 40.0]);
    r.step(vec![]);
    let (a1, a2) = (r.find("A1"), r.find("A2"));
    let border = egui::pos2(a2.x + 60.0, a2.y - 13.5);
    r.drag(border, border + egui::vec2(0.0, 35.0));
    assert!((r.find("A2").y - a2.y - 35.0).abs() < 1.0 && r.find("A1") == a1, "{:?}", r.app.timeline.audio[0].height);
    assert!((r.app.timeline.audio[0].height.unwrap() - 75.0 / 40.0).abs() < 0.02);
    r.app.undo();
    assert_eq!(r.app.timeline.audio[0].height, None);
    wheel(&mut r, Modifiers::SHIFT, egui::pos2(x(5.0), a1.y), -100.0);
    let h = r.app.prefs.track_h.unwrap();
    assert!(h[0] == 50.0 && h[1] < 32.0, "{h:?}");
}

/// Right on a cut the normal pointer rolls it, beside it only that clip changes; the trim tool slides by the name.
#[test]
fn cuts_roll_and_clips_slide() {
    let mut r = rig("roll");
    (r.app.pps, r.app.scroll, r.app.prefs.snapping) = (60.0, 0.0, false);
    put(&mut r, 0, 0, (0, 4), 0, 0);
    put(&mut r, 1, 4, (3, 7), 0, 0);
    put(&mut r, 0, 8, (3, 7), 0, 0);
    r.app.selection.clear();
    r.step(vec![]);
    let y = r.find("V1").y + 20.0;
    let at = |s: f32, px: f32| egui::pos2(x(s) + px, y);
    r.drag(at(4.0, 1.0), at(5.0, 1.0));
    assert_eq!(row(&r, Kind::Video, 0), [(0, 0.0, 5.0), (1, 5.0, 8.0), (0, 8.0, 12.0)]);
    assert_eq!(row(&r, Kind::Audio, 0), row(&r, Kind::Video, 0));
    r.app.undo();
    r.drag(at(4.0, 6.0), at(5.0, 6.0));
    assert_eq!(row(&r, Kind::Video, 0), [(0, 0.0, 4.0), (1, 5.0, 8.0), (0, 8.0, 12.0)]);
    r.app.undo();

    r.app.tool = super::Tool::Trim;
    r.step(vec![]);
    let bottom = r.find("A1").y - 13.5 - 4.0 - 8.0;
    r.drag(egui::pos2(x(6.0), bottom), egui::pos2(x(7.0), bottom));
    assert_eq!(row(&r, Kind::Video, 0), [(0, 0.0, 5.0), (1, 5.0, 9.0), (0, 9.0, 12.0)]);
    assert_eq!(r.app.timeline.video[0].clips[1].src_in, 3 * SEC, "it shows the same");
    r.app.undo();
    r.drag(at(6.0, 0.0), at(7.0, 0.0));
    assert_eq!((row(&r, Kind::Video, 0)[1], r.app.timeline.video[0].clips[1].src_in), ((1, 4.0, 8.0), 2 * SEC), "higher up it slips");
}

/// With nothing selected, Delete, Cut and Copy work from In to Out; Paste Insert makes room for what it pastes.
#[test]
fn a_marked_range_is_deleted_copied_and_pasted() {
    let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
    let mut r = rig("range-edit");
    put(&mut r, 0, 0, (0, 10), 0, 0);
    put(&mut r, 3, 12, (0, 2), 1, 0);
    put(&mut r, 2, 0, (0, 20), 0, 1);
    r.app.timeline.audio[1].no_auto = true;
    r.app.selection.clear();
    (r.app.timeline.mark_in, r.app.timeline.mark_out) = (Some(2 * SEC), Some(5 * SEC));
    let start = r.app.timeline.clone();

    r.step(vec![egui::Event::ModifiersChanged(ctrl), egui::Event::Copy]);
    r.step(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
    assert_eq!((r.app.timeline == start, r.app.clip_board.len()), (true, 2), "copying changes nothing");
    key(&mut r, Key::Backspace, Modifiers::NONE);
    let split = |b: f64| vec![(0, 0.0, 2.0), (0, b, b + 5.0)];
    assert_eq!((row(&r, Kind::Video, 0), row(&r, Kind::Audio, 0)), (split(5.0), split(5.0)));
    assert_eq!((row(&r, Kind::Video, 1), row(&r, Kind::Audio, 1), r.app.timeline.mark_in), (vec![(3, 12.0, 14.0)], vec![(2, 0.0, 20.0)], None));
    r.app.undo();
    assert_eq!(r.app.timeline, start);
    r.step(vec![egui::Event::ModifiersChanged(ctrl | Modifiers::SHIFT), egui::Event::Cut]);
    r.step(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
    assert_eq!((row(&r, Kind::Video, 0), row(&r, Kind::Audio, 0), row(&r, Kind::Video, 1)), (split(2.0), split(2.0), vec![(3, 9.0, 11.0)]));
    let v = &r.app.timeline.video[0].clips;
    assert!(v[0].link != v[1].link && v[1].link == r.app.timeline.audio[0].clips[1].link);

    // Back where it came from: what follows moves along, on the title's track too.
    r.app.timeline_mon.playhead = 2 * SEC;
    r.step(vec![egui::Event::ModifiersChanged(ctrl | Modifiers::SHIFT), egui::Event::Paste("x".into())]);
    r.step(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
    let whole = vec![(0, 0.0, 2.0), (0, 2.0, 5.0), (0, 5.0, 10.0)];
    assert_eq!((row(&r, Kind::Video, 0), row(&r, Kind::Audio, 0), row(&r, Kind::Video, 1)), (whole.clone(), whole, vec![(3, 12.0, 14.0)]));
    assert_eq!(r.app.timeline.video[0].clips[1].src_in, 2 * SEC);
    r.app.undo();
    assert_eq!(row(&r, Kind::Video, 0), split(2.0));

    // Clips that are selected come before the marks.
    (r.app.timeline.mark_in, r.app.timeline.mark_out) = (Some(0), Some(20 * SEC));
    r.app.selection = vec![ClipRef { kind: Kind::Video, track: 1, start: 9 * SEC }];
    key(&mut r, Key::Delete, Modifiers::NONE);
    assert_eq!((row(&r, Kind::Video, 1).len(), row(&r, Kind::Video, 0).len()), (0, 2));
}

/// Let a clip from the media pool go over `p` with these keys held.
fn drop_media(r: &mut Rig, m: Modifiers, media: usize, p: egui::Pos2) {
    r.step(vec![egui::Event::PointerMoved(p), egui::Event::ModifiersChanged(m)]);
    egui::DragAndDrop::set_payload(r.ctx(), super::DragMedia(vec![media]));
    r.step(vec![]);
    r.step(vec![egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: m }]);
    r.step(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
}

/// Edits go to the tracks picked in the headers, and either half can be left out, there or while dropping.
#[test]
fn edits_go_where_they_are_sent() {
    let mut r = rig("dest");
    (r.app.pps, r.app.scroll, r.app.prefs.snapping) = (60.0, 0.0, false);
    put(&mut r, 1, 0, (0, 2), 0, 0);
    r.app.timeline.video.resize_with(2, Default::default);
    r.app.timeline.audio.resize_with(2, Default::default);
    let rows = |r: &Rig| [row(r, Kind::Video, 0), row(r, Kind::Video, 1), row(r, Kind::Audio, 0), row(r, Kind::Audio, 1)].map(|t| t.len());
    r.app.source = Some(r.app.media[0].path.clone());
    r.app.source_marks = (Some(0), Some(SEC));
    r.step(vec![]);
    let click = |r: &mut Rig, name: &str| {
        let p = r.find(name);
        r.drag(p, p);
    };
    // Picture to V2, sound off.
    click(&mut r, "V2");
    click(&mut r, "A1");
    assert_eq!(r.app.destinations(), [Some(1), None]);
    r.app.timeline_mon.playhead = 4 * SEC;
    key(&mut r, Key::F10, Modifiers::NONE);
    assert_eq!((rows(&r), r.app.timeline.video[1].clips[0].link), ([1, 1, 1, 0], 0));
    r.app.undo();
    // A locked destination: the lowest track that isn't.
    r.app.timeline.video[1].locked = true;
    click(&mut r, "A2");
    assert_eq!(r.app.destinations(), [Some(0), Some(1)]);
    r.app.timeline.video[1].locked = false;
    key(&mut r, Key::F10, Modifiers::NONE);
    assert_eq!(rows(&r), [1, 1, 1, 1]);
    r.app.undo();
    // Both off: nothing happens, and it says why.
    r.app.dest = [None, None];
    key(&mut r, Key::F10, Modifiers::NONE);
    assert_eq!((rows(&r), r.app.status.contains("click a track's number")), ([1, 0, 1, 0], true));
    key(&mut r, Key::ArrowUp, Modifiers::CTRL | Modifiers::COMMAND | Modifiers::ALT);
    key(&mut r, Key::ArrowUp, Modifiers::CTRL | Modifiers::COMMAND | Modifiers::ALT);
    assert_eq!(r.app.dest, [Some(1), None]);

    // Drops: Shift only the picture, Alt only the sound (a photo still lands), Ctrl+Shift pushes along.
    let at = |s: f32, y: f32| egui::pos2(x(s), y);
    let (v1, v2) = (r.find("V1").y, r.find("V2").y);
    drop_media(&mut r, Modifiers::SHIFT, 0, at(3.0, v2));
    assert_eq!(rows(&r), [1, 1, 1, 0]);
    r.app.undo();
    drop_media(&mut r, Modifiers::ALT, 0, at(3.0, v2));
    assert_eq!(rows(&r), [1, 0, 2, 0]);
    r.app.undo();
    drop_media(&mut r, Modifiers::ALT, 3, at(3.0, v2));
    assert_eq!(rows(&r), [1, 1, 1, 0]);
    r.app.undo();
    drop_media(&mut r, Modifiers::CTRL | Modifiers::COMMAND | Modifiers::SHIFT, 0, at(1.0, v1));
    assert_eq!((row(&r, Kind::Video, 0), row(&r, Kind::Audio, 0).len()), (vec![(1, 0.0, 1.0), (0, 1.0, 11.0), (1, 11.0, 12.0)], 3));
}

#[test]
fn replace_on_top_ripple_overwrite_and_fit_to_fill() {
    let mut r = rig("four-edits");
    put(&mut r, 1, 0, (0, 2), 0, 0);
    put(&mut r, 1, 2, (0, 4), 0, 0);
    put(&mut r, 1, 8, (0, 2), 0, 0);
    let start = r.app.timeline.clone();
    r.app.source = Some(r.app.media[0].path.clone());
    let edit = |r: &mut Rig, k: Key, m: Modifiers, at: i64, marks: (i64, i64)| {
        r.app.timeline = start.clone();
        r.app.undo.clear();
        r.app.timeline_mon.playhead = at * SEC;
        r.app.source_marks = (Some(marks.0 * SEC), Some(marks.1 * SEC));
        key(r, k, m);
    };
    let both = |r: &Rig| {
        assert_eq!(row(r, Kind::Video, 0), row(r, Kind::Audio, 0));
        assert_eq!(r.app.undo.len(), 1);
        row(r, Kind::Video, 0)
    };
    // Replace: second 6 of the source is lined up with second 3 of the timeline, so the clip starts at its second 5.
    r.app.source_mon.playhead = 6 * SEC;
    edit(&mut r, Key::F11, Modifiers::NONE, 3, (0, 1));
    assert_eq!((both(&r), r.app.timeline.video[0].clips[1].src_in), (vec![(1, 0.0, 2.0), (0, 2.0, 6.0), (1, 8.0, 10.0)], 5 * SEC));
    r.app.source_mon.playhead = SEC / 2;
    edit(&mut r, Key::F11, Modifiers::NONE, 3, (0, 1));
    assert!(r.app.undo.is_empty() && r.app.status.contains("too short"));

    // On top: a new video track, and sound under what's there.
    edit(&mut r, Key::F12, Modifiers::NONE, 1, (0, 3));
    assert_eq!((both(&r).len(), row(&r, Kind::Video, 1), row(&r, Kind::Audio, 1)), (3, vec![(0, 1.0, 4.0)], vec![(0, 1.0, 4.0)]));

    // Ripple overwrite: one second instead of four.
    edit(&mut r, Key::F10, Modifiers::SHIFT, 3, (4, 5));
    assert_eq!(both(&r), [(1, 0.0, 2.0), (0, 2.0, 3.0), (1, 5.0, 7.0)]);
    // Of a stretch marked over a cut, and longer than it was.
    r.app.timeline = start.clone();
    edit(&mut r, Key::F10, Modifiers::SHIFT, 0, (0, 1));
    let mut marked = start.clone();
    (marked.mark_in, marked.mark_out) = (Some(SEC), Some(3 * SEC));
    r.app.timeline = marked;
    r.app.undo.clear();
    r.app.source_marks = (Some(0), Some(5 * SEC));
    key(&mut r, Key::F10, Modifiers::SHIFT);
    assert_eq!(both(&r), [(1, 0.0, 1.0), (0, 1.0, 6.0), (1, 6.0, 9.0), (1, 11.0, 13.0)]);

    // Fit to fill: six seconds in the two of the gap play three times as fast.
    edit(&mut r, Key::F11, Modifiers::SHIFT, 7, (3, 9));
    assert_eq!(both(&r)[2], (0, 6.0, 8.0));
    let c = &r.app.timeline.video[0].clips[2];
    assert_eq!((c.rate.speed, c.rate.file(c.src_in), c.rate.file(c.src_out)), (3.0, 3 * SEC, 9 * SEC));
    r.app.timeline_mon.playhead = 20 * SEC;
    r.app.undo.clear();
    key(&mut r, Key::F11, Modifiers::SHIFT);
    assert!(r.app.undo.is_empty(), "nothing there to fill");
}

#[test]
fn swapping_is_one_step_and_keeps_the_selection() {
    let mut r = rig("swap");
    put(&mut r, 0, 0, (0, 3), 0, 0);
    put(&mut r, 1, 3, (0, 5), 0, 0);
    let steps = r.app.undo.len();
    let m = Modifiers::CTRL | Modifiers::COMMAND | Modifiers::SHIFT;
    r.app.selection = vec![ClipRef { kind: Kind::Video, track: 0, start: 0 }];
    key(&mut r, Key::Period, m);
    assert_eq!((row(&r, Kind::Video, 0), r.app.undo.len()), (vec![(1, 0.0, 5.0), (0, 5.0, 8.0)], steps + 1));
    key(&mut r, Key::Comma, m);
    assert_eq!(row(&r, Kind::Video, 0), [(0, 0.0, 3.0), (1, 3.0, 8.0)]);
    key(&mut r, Key::Comma, m);
    assert!(r.app.undo.len() == steps + 2 && r.app.status.contains("touches"));
}

/// M adds a marker and then opens it; markers move, and get a length, by dragging on the ruler.
#[test]
fn markers_have_keys_a_length_and_can_be_dragged() {
    let mut r = rig("markers");
    (r.app.pps, r.app.scroll, r.app.prefs.snapping) = (60.0, 0.0, false);
    put(&mut r, 0, 0, (0, 10), 0, 0);
    r.app.timeline_mon.playhead = 2 * SEC;
    let marks = |r: &Rig| r.app.timeline.markers.iter().map(|m| (m.t / SEC, m.len / SEC)).collect::<Vec<_>>();
    key(&mut r, Key::M, Modifiers::NONE);
    assert!(marks(&r) == [(2, 0)] && r.app.dialog.is_none());
    key(&mut r, Key::M, Modifiers::NONE);
    assert!(marks(&r) == [(2, 0)] && matches!(&r.app.dialog, Some(super::Dialog::EditMarker { index: 0, .. })), "it stays, and opens");
    r.app.dialog = None;
    r.app.timeline_mon.playhead = 5 * SEC;
    r.step(vec![]);
    key(&mut r, Key::M, Modifiers::CTRL | Modifiers::COMMAND);
    assert!(matches!(&r.app.dialog, Some(super::Dialog::EditMarker { index: 1, .. })));
    r.app.dialog = None;
    r.step(vec![]);

    // The first past the second: they stay in order, and it's one undo step.
    // The playhead's time is in the ruler's corner, in the middle of its 38 points.
    let corner = r.find_all(&r.app.fps().timecode(5 * SEC)).into_iter().filter(|p| p.x < x(0.0)).max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
    let y = corner.y - 19.0 + 6.0;
    let ruler = |s: f32| egui::pos2(x(s), y);
    let steps = r.app.undo.len();
    r.drag(ruler(2.0), ruler(7.0));
    assert_eq!((marks(&r), r.app.undo.len()), (vec![(5, 0), (7, 0)], steps + 1));
    r.app.undo();
    drag_held(&mut r, Modifiers::ALT, ruler(5.0), ruler(8.0));
    assert_eq!(marks(&r), [(2, 0), (5, 3)]);
    r.drag(ruler(8.0), ruler(6.0));
    assert_eq!(marks(&r), [(2, 0), (5, 1)], "by its end");
    let saved = serde_json::to_string(&r.app.timeline).unwrap();
    assert_eq!(serde_json::from_str::<crate::timeline::Timeline>(&saved).unwrap(), r.app.timeline);
    // A click goes there and moves nothing; Alt+M removes it.
    r.drag(ruler(2.0), ruler(2.0));
    assert_eq!((r.app.timeline_mon.playhead, marks(&r).len()), (2 * SEC, 2));
    key(&mut r, Key::M, Modifiers::ALT);
    assert_eq!(marks(&r), [(5, 1)]);
}

#[test]
fn a_split_can_be_joined_again() {
    let mut r = rig("join");
    put(&mut r, 0, 0, (0, 10), 0, 0);
    r.app.selection.clear();
    let whole = r.app.timeline.clone();
    r.app.timeline_mon.playhead = 4 * SEC;
    key(&mut r, Key::B, Modifiers::CTRL | Modifiers::COMMAND);
    r.app.selection.clear();
    assert_eq!(row(&r, Kind::Audio, 0).len(), 2);
    key(&mut r, Key::Backslash, Modifiers::ALT);
    assert_eq!((&r.app.timeline.video, &r.app.timeline.audio), (&whole.video, &whole.audio));
    r.app.undo();
    assert_eq!(row(&r, Kind::Video, 0).len(), 2);
}

/// A drag let go on another page (a page's key pressed while the button was down) doesn't stop the live save.
#[test]
fn a_drag_left_on_another_page_doesnt_stop_saving() {
    let mut r = rig("left-drag");
    put(&mut r, 0, 0, (0, 5), 0, 0);
    r.app.prefs.live_save = true;
    r.step(vec![]);
    let at = r.find("one") + egui::vec2(20.0, 0.0);
    let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    r.step(vec![egui::Event::PointerMoved(at)]);
    r.step(vec![press(true)]);
    r.step(vec![egui::Event::PointerMoved(at + egui::vec2(9.0, 0.0))]);
    assert!(r.app.drag.is_some());
    r.app.page = Page::Media;
    r.step(vec![press(false)]);
    r.app.bins.push("New".into());
    r.app.bin_parent.push(0);
    let t0 = std::time::Instant::now();
    while r.app.edited() {
        assert!(t0.elapsed().as_secs() < 10, "never saved");
        r.step(vec![]);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Marks left behind the end of a shortened timeline: what's there is rendered, not black or nothing.
#[test]
fn marks_past_the_end_dont_spoil_a_render() {
    let mut r = rig("late-marks");
    put(&mut r, 0, 0, (0, 5), 0, 0);
    for (a, b, want) in [(1, 3, (1, 3)), (2, 9, (2, 5)), (7, 9, (0, 5))] {
        (r.app.timeline.mark_in, r.app.timeline.mark_out) = (Some(a * SEC), Some(b * SEC));
        r.step(vec![]);
        assert_eq!(r.app.render_span(), (want.0 * SEC, want.1 * SEC), "{a}..{b}");
    }
}

/// Files dropped on a timeline that aren't read yet when another one is opened only join the pool.
#[test]
fn a_drop_under_way_doesnt_land_on_another_timeline() {
    let mut r = rig("late-drop");
    put(&mut r, 0, 0, (0, 5), 0, 0);
    let path = std::env::temp_dir().join("rustcut-test").join("late-drop.wav");
    crate::clean::tests::write_wav(&path, &[0.1; 48_000], &[0.1; 48_000]);
    r.app.duplicate_timeline(0);
    let was = r.app.timeline.clone();
    r.app.switch_timeline(0);
    r.app.import(vec![path.clone()], super::Then::Place { at: SEC, v: 0, a: 0, first: std::time::Instant::now() });
    r.app.switch_timeline(1);
    let t0 = std::time::Instant::now();
    while !r.app.media.iter().any(|m| m.path == path) {
        assert!(t0.elapsed().as_secs() < 20, "{}", r.app.status);
        r.step(vec![]);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(r.app.timeline == was, "{:?}", row(&r, Kind::Audio, 0));
}

/// A pool item's new file is used wherever the old one was: in compositions with it as a second Media In too, on every
/// timeline, and after an undo.
#[test]
fn compositions_follow_a_relinked_file() {
    use crate::comp::{Comp, Op};
    let mut r = rig("relink-comp");
    put(&mut r, 0, 0, (0, 5), 0, 0);
    let clip = ClipRef { kind: Kind::Video, track: 0, start: 0 };
    let mut comp = Comp::new();
    comp.add(Op::Clip { path: r.app.media[1].path.clone(), shift: 0 }, [0.0; 2]);
    r.app.set_comp(clip, comp);
    r.step(vec![]);
    r.app.duplicate_timeline(0);
    r.app.split_at(2 * SEC);
    let new = std::path::PathBuf::from("no-such-folder/two");
    r.app.replace_file(1, new.clone());
    r.app.undo();
    let tl = r.app.timeline.clone();
    r.app.switch_timeline(0);
    for t in [&tl, &r.app.timeline] {
        let paths: Vec<_> = t.video[0].clips.iter().flat_map(|c| c.comp.as_ref().unwrap().clips()).map(|c| c.1.clone()).collect();
        assert_eq!(paths, [new.clone()]);
    }
}

/// A chord that means nothing on the open page isn't taken for the key without Shift or Alt.
#[test]
fn chords_of_other_pages_do_nothing() {
    let mut r = rig("chords");
    put(&mut r, 0, 0, (0, 5), 0, 0);
    let clip = ClipRef { kind: Kind::Video, track: 0, start: 0 };
    r.app.selection = vec![clip];
    r.app.timeline_mon.playhead = 2 * SEC;
    let was = r.app.timeline.clone();
    // Bypass Grades, Highlight, an added node and stills: all for the Color page.
    for (k, m) in [(Key::D, Modifiers::SHIFT), (Key::D, Modifiers::ALT), (Key::Q, Modifiers::ALT), (Key::W, Modifiers::ALT | Modifiers::SHIFT), (Key::P, Modifiers::COMMAND | Modifiers::ALT), (Key::B, Modifiers::ALT)] {
        key(&mut r, k, m);
        assert!(r.app.timeline == was && r.app.tool == super::Tool::Select, "{m:?} {k:?}");
    }
    key(&mut r, Key::L, Modifiers::ALT);
    assert!(!r.app.timeline_mon.is_playing());
    key(&mut r, Key::D, Modifiers::NONE);
    assert!(r.app.timeline != was);
}

/// Pick an item of a menu in the menu bar.
fn menu(r: &mut Rig, name: &str, item: &str) {
    let top = r.find_all(name).into_iter().min_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
    r.drag(top, top);
    let at = r.find_all(item).into_iter().min_by(|a, b| a.x.total_cmp(&b.x)).unwrap();
    r.drag(at, at);
}

/// Edit ▸ Delete does what the key does on the page that's open.
#[test]
fn the_edit_menu_acts_on_the_open_page() {
    let mut r = rig("edit-menu");
    put(&mut r, 0, 0, (0, 5), 0, 0);
    let clip = ClipRef { kind: Kind::Video, track: 0, start: 0 };
    r.app.selection = vec![clip];
    r.app.page = Page::Color;
    r.app.set_grade(clip, crate::grade::Grade { more: vec![Default::default()], ..Default::default() });
    r.step(vec![]);
    let len = |r: &Rig| r.app.timeline.video[0].clips.len();
    menu(&mut r, "Edit", "Delete");
    assert_eq!((len(&r), r.app.grade_of(clip).more.len()), (1, 0));
    r.app.page = Page::Media;
    r.app.selected_media = Some(2);
    r.step(vec![]);
    menu(&mut r, "Edit", "Ripple Delete");
    assert!(len(&r) == 1 && matches!(&r.app.dialog, Some(super::Dialog::RemoveMedia(m)) if m == &[2]));
}

/// The menu on a transition is the transition's, and the one on a marker that marker's.
/// A tall picture on a wide timeline: zooming makes all of it bigger, into the bars beside it.
#[test]
fn zooming_a_tall_clip_fills_the_bars() {
    let mut r = rig("zoom-tall");
    let file = std::env::temp_dir().join("rustcut-test").join("edit-zoom-tall").join("tall.png");
    let px: Vec<u8> = (0..90 * 160).flat_map(|i| if i % 90 < 45 { [255, 0, 0, 255] } else { [0, 0, 255, 255] }).collect();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    crate::decode::save_picture(&file, 90, 160, &px).unwrap();
    let info = Info { width: 90, height: 160, fps: (30, 1), duration: 3600 * SEC, has_audio: false, still: true };
    r.app.media.push(Media { path: file, name: "tall".into(), bin: 0, info, meta: Default::default(), thumb: None, thumb_px: None, offline: false });
    r.app.timeline.format = Some(crate::timeline::Format { width: 320, height: 180, fps: (30, 1) });
    put(&mut r, 4, 0, (0, 5), 0, 0);
    let clip = r.app.timeline.at(Kind::Video, 0, 0).unwrap();
    let colours = |r: &Rig| {
        let (p, fps) = (r.app.timeline_program(), r.app.fps());
        assert!(p == r.app.output_program());
        let f = std::thread::spawn(move || crate::player::still(&p, SEC, (320, 180), fps).unwrap()).join().unwrap();
        [30, 80, 130, 190, 240, 290].map(|x| match f.rgba[(90 * 320 + x) * 4..][..3] { [r, _, b] if r > 200 && b < 50 => 'r', [r, _, b] if b > 200 && r < 50 => 'b', _ => '-' }).iter().collect::<String>()
    };
    assert_eq!(colours(&r), "--rb--");
    let mut comp = r.app.comp_of(clip);
    let id = comp.inspector();
    let crate::comp::Op::Inspector(f) = &mut comp.node_mut(id).unwrap().op else { panic!() };
    f.xform.size = 2.0;
    r.app.set_comp(clip, comp);
    assert_eq!(colours(&r), "-rrbb-");
    // A Time Stretcher after that doesn't cut it off at its own frame.
    let mut comp = r.app.comp_of(clip);
    let slow = comp.add(crate::comp::Op::Stretch { frame: 0.0, fill: crate::flow::Fill::Flow, count: None }, [0.0; 2]);
    comp.insert_after(id, slow);
    r.app.set_comp(clip, comp);
    assert_eq!(colours(&r), "-rrbb-");
    // With a fade as well.
    r.app.timeline.get_mut(clip).unwrap().fade_in = SEC / 2;
    assert_eq!(colours(&r), "-rrbb-");
    // Zoom to Fit: it fills the frame by itself, and sizes go on from there.
    let sized = |r: &mut Rig, x: f32, y: f32| {
        let mut c = r.app.comp_of(clip);
        let id = c.inspector();
        let n = c.node_mut(id).unwrap();
        n.use_sizes(true);
        n.op.xform_mut().unwrap().sizes = Some([x, y]);
        r.app.set_comp(clip, c);
    };
    r.app.timeline.fill = true;
    for (x, y, want) in [(1.0, 1.0, "rrrbbb"), (0.6, 1.0, "-rrbb-"), (0.3, 1.0, "--rb--"), (0.3, 3.0, "--rb--")] {
        sized(&mut r, x, y);
        assert_eq!(colours(&r), want, "{x} {y}");
    }
    r.app.timeline.get_mut(clip).unwrap().comp = None;
    r.app.timeline.get_mut(clip).unwrap().fade_in = 0;
    assert_eq!(colours(&r), "rrrbbb", "straight from the file");
    // A window on the grade stays on the clip's own middle, whatever is cut off.
    let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(320.0, 180.0));
    r.app.timeline_mon.canvas = Some([320, 180]);
    if let Some(own) = r.app.clip_rect(clip, screen) {
        assert!((own.width() - 320.0).abs() < 1.0 && own.height() > 500.0, "{own:?}");
    }
    // A render of yet another shape has bars around the timeline's frame.
    let (p, fps) = (r.app.output_program(), r.app.fps());
    let f = std::thread::spawn(move || {
        crate::mf::init_thread().unwrap();
        let mut reels = crate::player::Reels::new(None, 8192);
        crate::player::picture(&p, &mut reels, SEC, (320, 180), fps, (180, 320)).unwrap()
    }).join().unwrap();
    let clear = |y: usize| f.px[y * f.w + 90][3] < 0.5;
    assert!(clear(40) && !clear(160) && clear(280));
}

#[test]
fn the_pool_shows_which_parts_are_used() {
    let mut r = rig("used-parts");
    let len = 10 * SEC;
    r.app.media[0].info.duration = len;
    r.app.timeline = Default::default();
    put(&mut r, 0, 0, (1, 3), 0, 0);
    put(&mut r, 0, 4, (2, 5), 0, 0);
    put(&mut r, 0, 9, (8, 9), 0, 0);
    let near = |r: &Rig, want: &[[f32; 2]]| {
        let got = r.app.used_parts().remove(&0).unwrap_or_default();
        assert!(got.len() == want.len() && got.iter().flatten().zip(want.iter().flatten()).all(|(a, b)| (a - b).abs() < 1e-3), "{got:?}");
    };
    near(&r, &[[0.1, 0.5], [0.8, 0.9]]);
    r.app.new_timeline("Other");
    near(&r, &[]);
    r.app.switch_timeline(0);
    near(&r, &[[0.1, 0.5], [0.8, 0.9]]);
    r.step(vec![]);
}

#[test]
fn a_clip_is_sized_by_size_and_aspect_or_by_x_and_y() {
    let mut r = rig("size-aspect");
    put(&mut r, 0, 0, (0, 5), 0, 0);
    let clip = r.app.timeline.at(Kind::Video, 0, 0).unwrap();
    r.app.selection = vec![clip];
    let mut c = r.app.comp_of(clip);
    let id = c.inspector();
    let x = c.node_mut(id).unwrap().op.xform_mut().unwrap();
    (x.size, x.aspect) = (2.0, 1.5);
    r.app.set_comp(clip, c);
    r.step(vec![]);
    let (steps, before) = (r.app.undo.len(), r.app.output_program());
    let xform = |r: &Rig| r.app.comp_of(clip).node_mut(id).unwrap().op.xform_mut().unwrap().clone();
    r.find("Aspect");
    r.click_text("Use size and aspect");
    assert_eq!((xform(&r).sizes, r.app.undo.len()), (Some([3.0, 2.0]), steps + 1));
    r.find("Size X");
    r.find("Size Y");
    r.click_text("Use size and aspect");
    assert!(r.app.output_program() == before, "there and back");
}

#[test]
fn a_transform_change_reaches_every_selected_clip() {
    let mut r = rig("transform-all");
    for i in 0..4 {
        put(&mut r, 0, i * 2, (0, 2), 0, 0);
    }
    let clips: Vec<ClipRef> = (0..4).map(|i| r.app.timeline.at(Kind::Video, 0, i * 2 * SEC).unwrap()).collect();
    let xform = |r: &Rig, i: usize| {
        let mut c = r.app.comp_of(clips[i]);
        let id = c.inspector();
        c.node_mut(id).unwrap().op.xform_mut().unwrap().clone()
    };
    // The second is turned, sized by X and Y and has a moving position; the last isn't selected.
    let mut c = r.app.comp_of(clips[1]);
    let id = c.inspector();
    let n = c.node_mut(id).unwrap();
    n.op.xform_mut().unwrap().angle = 20.0;
    n.op.xform_mut().unwrap().sizes = Some([3.0, 2.0]);
    n.toggle_key("Center X", SEC);
    r.app.set_comp(clips[1], c);
    r.app.selection = clips[..3].to_vec();
    r.step(vec![]);
    r.step(vec![]);
    let (steps, before) = (r.app.undo.len(), r.app.timeline.clone());
    r.find("3 clips selected: changes go to all but shake, stabilization and the speed points' values");
    r.click_text("Flip horizontal");
    assert_eq!([0, 1, 2, 3].map(|i| xform(&r, i).flip_h), [true, true, true, false]);
    assert_eq!((xform(&r, 1).angle, xform(&r, 1).sizes, r.app.undo.len()), (20.0, Some([3.0, 2.0]), steps + 1), "only what changed, in one step");
    // A size: the second one goes by size and aspect then, and keeps its aspect.
    type_in(&mut r, "Size", "1.000", "2");
    let size = |r: &Rig, i: usize| (xform(r, i).size, xform(r, i).aspect);
    assert_eq!([0, 1, 2, 3].map(|i| size(&r, i)), [(2.0, 1.0), (2.0, 1.5), (2.0, 1.0), (1.0, 1.0)]);
    assert_eq!(xform(&r, 1).angle, 20.0);
    // A position: where it moves already, that's a key.
    // It's shown in the timeline's pixels from the middle; a quarter to the left here.
    let quarter = r.app.clip_size(clips[0])[0] / 4.0;
    type_in(&mut r, "Position X", "0", &format!("-{quarter}"));
    let keys = r.app.comp_of(clips[1]).node(id).unwrap().anim["Center X"].keys.iter().map(|k| (k.t, k.v)).collect::<Vec<_>>();
    assert_eq!(keys, [(0, 0.25), (SEC, 0.5)]);
    assert_eq!([0, 2, 3].map(|i| xform(&r, i).center), [[0.25, 0.5], [0.25, 0.5], [0.5, 0.5]]);
    // The switch goes for all as well. On another page only the clip worked on changes.
    r.click_text("Use size and aspect");
    assert_eq!([0, 1, 2, 3].map(|i| xform(&r, i).sizes), [Some([2.0, 2.0]), Some([3.0, 2.0]), Some([2.0, 2.0]), None]);
    // So do the clip's other settings.
    let fx = |r: &Rig, i: usize| {
        let mut c = r.app.comp_of(clips[i]);
        let id = c.inspector();
        let crate::comp::Op::Inspector(f) = c.node(id).unwrap().op.clone() else { unreachable!() };
        (f.crop[0], f.opacity)
    };
    type_in(&mut r, "Crop Left", "0", &quarter.to_string());
    assert_eq!([0, 1, 2, 3].map(|i| fx(&r, i).0), [0.25, 0.25, 0.25, 0.0]);
    type_in(&mut r, "Opacity", "100.0", "40");
    assert_eq!([0, 1, 2, 3].map(|i| fx(&r, i).1), [0.4, 0.4, 0.4, 1.0]);
    r.app.page = Page::Compose;
    assert!(r.app.selected_with(clips[0]).is_empty());
    r.app.page = Page::Edit;
    while r.app.undo.len() > steps {
        r.app.undo();
    }
    assert!(r.app.timeline == before);
}

/// Volume, speed and dropped effects, too; a clip that isn't selected keeps its own.
#[test]
fn sound_speed_and_effects_reach_every_selected_clip() {
    let mut r = rig("settings-all");
    for i in 0..3 {
        put(&mut r, 0, i * 3, (0, 2), 0, 0);
    }
    let of = |r: &Rig, k: Kind| r.app.timeline.tracks(k)[0].clips.iter().map(|c| ClipRef { kind: k, track: 0, start: c.start }).collect::<Vec<_>>();
    let sounds = of(&r, Kind::Audio);
    r.app.selection = sounds[..2].to_vec();
    r.app.panels.inspector_tab = 1;
    r.step(vec![]);
    r.step(vec![]);
    let steps = r.app.undo.len();
    r.find("2 clips selected: volume, pan and speed go to all");
    type_in(&mut r, "Volume (dB)", "0.00", "-12");
    assert_eq!(r.app.timeline.audio[0].clips.iter().map(|c| c.volume).collect::<Vec<_>>(), [-12.0, -12.0, 0.0]);
    assert_eq!(r.app.undo.len(), steps + 1);
    // One already plays at half speed: turning round keeps that. The clips stay selected as they move.
    let pictures = of(&r, Kind::Video);
    r.app.change_speed(&pictures[1..2], 0.5);
    let pictures = of(&r, Kind::Video);
    r.app.selection = pictures[..2].to_vec();
    r.app.panels.inspector_tab = 0;
    let speeds = |r: &Rig| r.app.timeline.video[0].clips.iter().map(|c| c.rate.speed).collect::<Vec<_>>();
    for (i, want) in [[-1.0, -0.5, 1.0], [-2.0, -2.0, 1.0]].into_iter().enumerate() {
        r.step(vec![]);
        scroll_to(&mut r, "Play backwards");
        if i == 0 { r.click_text("Play backwards") } else { type_in(&mut r, "Speed (%)", "100.0", "200") }
        assert_eq!(speeds(&r), want);
        assert_eq!(r.app.selection, of(&r, Kind::Video)[..2]);
    }
    // An effect let go on one of them is for both.
    let i = super::effects::library().iter().position(|x| x.name == "Sepia").unwrap();
    let at = r.app.selection[1];
    r.app.drop_effect(i, Some(at), None, at.start);
    let effects = r.app.timeline.video[0].clips.iter().map(|c| c.comp.as_ref().is_some_and(|c| c.nodes.iter().any(|n| matches!(n.op, crate::comp::Op::Fx(_))))).collect::<Vec<_>>();
    assert_eq!(effects, [true, true, false]);
}

#[test]
fn timelines_are_made_and_set_up_from_the_pool() {
    let mut r = rig("pool-timelines");
    r.step(vec![]);
    let right = |r: &mut Rig, at: egui::Pos2| r.drag_with(egui::PointerButton::Secondary, at, at);
    let name = r.app.timelines[0].name.clone();
    // An empty spot, under everything in the pool; then with the pool empty.
    for i in 0..2 {
        let at = if i == 0 { r.find_all(&name).into_iter().chain(r.find_all("clip")).filter(|p| p.x < 400.0).max_by(|a, b| a.y.total_cmp(&b.y)).unwrap() + egui::vec2(0.0, 60.0) } else { r.find("No clips here") + egui::vec2(0.0, 40.0) };
        right(&mut r, at);
        r.click_text("New Timeline…");
        assert!(matches!(&r.app.dialog, Some(super::Dialog::NameTimeline { index: None, format: Some(_), .. })), "{i}");
        r.click_text("Create");
        assert_eq!((r.app.timelines.len(), r.app.current_tl), (2 + i, 1 + i));
        r.app.bins.push("Empty".into());
        r.app.bin_parent.push(0);
        r.app.bin = r.app.bins.len() - 1;
        r.step(vec![]);
    }
    // The settings of one that isn't open: only that one changes, with a step in its own history.
    r.app.bin = 0;
    r.step(vec![]);
    let open = r.app.timeline.clone();
    let steps = r.app.tl_undo[0].0.len();
    let at = r.find(&name);
    right(&mut r, at);
    r.click_text("Timeline Settings…");
    if let Some(super::Dialog::NameTimeline { format, .. }) = &mut r.app.dialog {
        *format = Some((Some(crate::timeline::Format { width: 1922, height: 1080, fps: (50, 1) }), true));
    }
    r.step(vec![]);
    // A typed number counts when Enter also closes the window.
    r.click_text("1922");
    r.step(vec![]);
    r.step(vec![egui::Event::Key { key: egui::Key::A, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::COMMAND }, egui::Event::Text("1440".into())]);
    r.step(vec![egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }]);
    assert!(r.app.dialog.is_none());
    assert!(r.app.timelines[0].timeline.fill);
    let f = r.app.timelines[0].timeline.format.unwrap();
    assert_eq!((f.width, f.height, f.fps), (1440, 1080, (50, 1)));
    assert!(r.app.timeline == open && r.app.tl_undo[0].0.len() == steps + 1);
    r.app.switch_timeline(0);
    assert_eq!(r.app.canvas(), Some([1440, 1080]));
    r.app.undo();
    assert_ne!(r.app.canvas(), Some([1440, 1080]));
}

#[test]
fn right_click_acts_on_what_is_under_it() {
    let mut r = rig("right-click");
    (r.app.pps, r.app.scroll, r.app.prefs.snapping) = (60.0, 0.0, false);
    put(&mut r, 0, 0, (0, 5), 0, 0);
    put(&mut r, 1, 5, (2, 7), 0, 0);
    r.app.selection.clear();
    r.app.timeline_mon.playhead = 5 * SEC;
    r.app.add_transition(&[Kind::Video]);
    let trans = |r: &Rig| r.app.timeline.video[0].clips.iter().filter(|c| c.trans_in.is_some()).count();
    assert_eq!(trans(&r), 1);
    r.app.cut_sel = None;
    r.step(vec![]);
    let at = egui::pos2(x(5.1), r.find("V1").y + 60.0);
    r.drag_with(egui::PointerButton::Secondary, at, at);
    r.click_text("Delete Transition");
    assert_eq!((trans(&r), row(&r, Kind::Video, 0).len()), (0, 2));

    r.app.timeline_mon.playhead = 3 * SEC;
    r.app.add_marker(false);
    r.app.timeline_mon.playhead = 7 * SEC;
    r.step(vec![]);
    let corner = r.find_all(&r.app.fps().timecode(7 * SEC)).into_iter().filter(|p| p.x < x(0.0)).max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
    let at = egui::pos2(x(3.0), corner.y - 13.0);
    r.drag_with(egui::PointerButton::Secondary, at, at);
    r.click_text("Edit Marker…");
    assert!(matches!(&r.app.dialog, Some(super::Dialog::EditMarker { index: 0, .. })) && r.app.timeline.markers.len() == 1);
}

/// Clips the search hides aren't picked any more.
#[test]
fn delete_leaves_clips_the_search_hides() {
    let mut r = rig("pool-search");
    let ctrl = |r: &mut Rig, name: &str| {
        let at = r.find(name);
        drag_held(r, Modifiers::COMMAND | Modifiers::CTRL, at, at);
    };
    r.click_text("one");
    ctrl(&mut r, "two");
    assert_eq!(r.app.pool_selected(), [0, 1]);
    r.app.pool_search = "mus".into();
    r.step(vec![]);
    ctrl(&mut r, "music");
    key(&mut r, Key::Delete, Modifiers::NONE);
    assert!(matches!(&r.app.dialog, Some(super::Dialog::RemoveMedia(m)) if m == &[2]), "{:?}", r.app.pool_sel);
}

/// Y picks clips, so Delete is for them and not for the volume key or the transition picked before.
#[test]
fn delete_follows_the_last_selection() {
    let mut r = rig("last-picked");
    put(&mut r, 0, 1, (0, 5), 0, 0);
    let sound = ClipRef { kind: Kind::Audio, track: 0, start: SEC };
    r.app.timeline.get_mut(sound).unwrap().volume_keys.set(2 * SEC, -6.0);
    (r.app.selection, r.app.vol_key) = (vec![sound], Some((sound, 2 * SEC)));
    r.app.timeline_mon.playhead = 0;
    key(&mut r, Key::Y, Modifiers::NONE);
    assert_eq!(r.app.selection, [sound]);
    key(&mut r, Key::Backspace, Modifiers::NONE);
    assert_eq!(row(&r, Kind::Audio, 0), []);
}

/// The gear closes Settings also while its Keyboard page waits for a key; the keys then work again.
#[test]
fn keys_work_after_settings_close_while_waiting() {
    let mut r = rig("capture");
    put(&mut r, 0, 0, (0, 5), 0, 0);
    r.app.selection = vec![ClipRef { kind: Kind::Video, track: 0, start: 0 }];
    r.app.settings_page = Some(super::settings::Page::Keyboard);
    r.step(vec![]);
    r.app.keymap_ed.capturing = Some("split".into());
    r.app.settings_page = None; // what the gear does
    r.step(vec![]);
    key(&mut r, Key::D, Modifiers::NONE);
    assert!(r.app.timeline.video[0].clips[0].disabled);
}

/// Undo pressed in the middle of a drag would take a step out of the history for good.
#[test]
fn undo_waits_for_the_drag_to_end() {
    let mut r = rig("undo-drag");
    (r.app.pps, r.app.scroll, r.app.prefs.snapping) = (60.0, 0.0, false);
    put(&mut r, 0, 0, (0, 3), 0, 0);
    put(&mut r, 1, 8, (0, 3), 0, 0);
    r.app.selection.clear();
    r.step(vec![]);
    let at = egui::pos2(x(9.0), r.find("V1").y);
    let press = |pressed, pos| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
    r.step(vec![egui::Event::PointerMoved(at)]);
    r.step(vec![press(true, at)]);
    r.step(vec![egui::Event::PointerMoved(at + egui::vec2(60.0, 0.0))]);
    key(&mut r, Key::Z, Modifiers::COMMAND | Modifiers::CTRL);
    r.step(vec![egui::Event::PointerMoved(at + egui::vec2(120.0, 0.0))]);
    r.step(vec![press(false, at + egui::vec2(120.0, 0.0))]);
    r.step(vec![]);
    let clips = |r: &Rig| row(r, Kind::Video, 0).iter().map(|c| c.1).collect::<Vec<_>>();
    assert_eq!(clips(&r), [0.0, 10.0]);
    for left in [vec![0.0, 8.0], vec![0.0], vec![]] {
        r.app.undo();
        assert_eq!(clips(&r), left);
    }
}

/// A press in the pool that picks nothing leaves Delete nothing to do: not the gap or the In to Out range on the
/// timeline. Shift+V turns Delete to the timeline again.
#[test]
fn delete_after_a_press_in_the_pool_spares_the_timeline() {
    let mut r = rig("pool-empty");
    put(&mut r, 0, 1, (0, 5), 0, 0);
    r.app.selection.clear();
    (r.app.timeline.mark_in, r.app.timeline.mark_out) = (Some(2 * SEC), Some(3 * SEC));
    r.step(vec![]);
    let was = r.app.timeline.clone();
    r.click_text("two");
    let empty = r.find("photo") + egui::vec2(0.0, 90.0);
    r.drag(empty, empty);
    assert!(r.app.pool_focus == Some(Page::Edit) && r.app.pool_selected().is_empty());
    key(&mut r, Key::Delete, Modifiers::NONE);
    assert!(r.app.timeline == was && r.app.dialog.is_none());
    r.click_text("two");
    r.app.timeline_mon.playhead = 0;
    key(&mut r, Key::V, Modifiers::SHIFT);
    assert!(r.app.gap().is_some());
    key(&mut r, Key::Delete, Modifiers::NONE);
    assert!(r.app.dialog.is_none() && row(&r, Kind::Video, 0) == [(0, 0.0, 5.0)]);
    // The menu lies over the pool, but isn't a press in it.
    r.app.undo();
    r.app.gap_sel = Some((Kind::Video, 0, 0, SEC));
    menu(&mut r, "Edit", "Ripple Delete");
    assert!(r.app.dialog.is_none() && row(&r, Kind::Video, 0) == [(0, 0.0, 5.0)]);
}

fn vid(track: usize, start: i64) -> ClipRef {
    ClipRef { kind: Kind::Video, track, start: start * SEC }
}

/// A subtitle track on top, with captions over seconds 0..2 and 3..5.
fn captions(r: &mut Rig) -> usize {
    r.app.add_subtitle_track();
    let track = r.app.timeline.video.len() - 1;
    for at in [0, 3] {
        r.app.timeline_mon.playhead = at * SEC;
        r.app.add_caption(track);
        r.app.timeline.video[track].clips.last_mut().unwrap().src_out = 2 * SEC;
    }
    r.app.selection.clear();
    track
}

/// Place on Top, and drops above every track, make tracks under the subtitles.
#[test]
fn new_tracks_go_under_the_subtitles() {
    let mut r = rig("under-subtitles");
    (r.app.pps, r.app.scroll, r.app.prefs.snapping) = (60.0, 0.0, false);
    r.app.prefs.track_h = Some([40.0; 2]); // room above them
    put(&mut r, 1, 0, (0, 8), 0, 0);
    captions(&mut r);
    r.app.source = Some(r.app.media[0].path.clone());
    r.app.source_marks = (Some(0), Some(3 * SEC));
    r.app.timeline_mon.playhead = SEC;
    let start = r.app.timeline.clone();
    key(&mut r, Key::F12, Modifiers::NONE);
    let layout = |r: &Rig| r.app.timeline.video.iter().map(|t| (t.subtitle.is_some(), t.clips.len())).collect::<Vec<_>>();
    assert_eq!(layout(&r), [(false, 1), (false, 1), (true, 2)], "{}", r.app.status);
    r.app.undo();
    assert_eq!(r.app.timeline, start);

    // Two clips let go above it all: both land on one new track.
    for empty in [false, true] {
        r.app.timeline = start.clone();
        if empty {
            r.app.timeline.video[1].clips.clear();
        }
        r.step(vec![]);
        let top = r.find("ST").y - 20.0;
        r.app.pool_sel = vec![0, 3];
        r.step(vec![egui::Event::PointerMoved(egui::pos2(x(1.0), top))]);
        egui::DragAndDrop::set_payload(r.ctx(), super::DragMedia(vec![0, 3]));
        r.step(vec![egui::Event::PointerMoved(egui::pos2(x(1.0), top))]);
        r.step(vec![egui::Event::PointerButton { pos: egui::pos2(x(1.0), top), button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        assert_eq!(layout(&r), [(false, 1), (false, 2), (true, if empty { 0 } else { 2 })], "{}", r.app.status);
    }
}

/// Copied captions go back among the subtitles, and pictures under them, whatever tracks there are by then.
#[test]
fn pasted_captions_find_their_track() {
    let mut r = rig("paste-captions");
    put(&mut r, 1, 0, (0, 8), 0, 0);
    let st = captions(&mut r);
    r.app.selection = vec![vid(st, 0)];
    let ctx = r.ctx().clone();
    r.app.copy_clips(&ctx);
    r.app.add_track(Kind::Video);
    put(&mut r, 0, 0, (0, 10), 1, 1);
    r.app.timeline_mon.playhead = 6 * SEC;
    r.app.paste_clips(false);
    assert_eq!((row(&r, Kind::Video, 1).len(), row(&r, Kind::Video, 2).len()), (1, 3), "not over the picture on V2");
    r.app.undo();
    // On a timeline without any, on a subtitle track of its own.
    r.app.new_timeline("Other");
    r.app.paste_clips(true);
    assert!(r.app.timeline.video.len() == 2 && r.app.timeline.video[1].subtitle.is_some() && r.app.timeline.video[1].clips.len() == 1);

    // A picture from V2 on a timeline whose second track has the subtitles, locked.
    r.app.switch_timeline(0);
    r.app.selection = vec![vid(1, 0)];
    r.app.timeline.solo.0 = true;
    r.app.copy_clips(&ctx);
    r.app.switch_timeline(1);
    for (locked, no_auto) in [(true, false), (false, true)] {
        let before = r.app.timeline.clone();
        let st = r.app.timeline.video.last_mut().unwrap();
        (st.locked, st.no_auto) = (locked, no_auto);
        r.app.paste_clips(false);
        assert_eq!((r.app.timeline.video.len(), row(&r, Kind::Video, 1).len(), r.app.timeline.video[2].subtitle.is_some()), (3, 1, true), "{}", r.app.status);
        r.app.timeline = before;
    }
}

/// A locked clip that's still selected isn't trimmed, and nothing else moves as if it had been.
#[test]
fn trimming_a_locked_clip_moves_nothing() {
    let mut r = rig("locked-trim");
    put(&mut r, 3, 0, (0, 6), 0, 0);
    put(&mut r, 3, 7, (0, 2), 1, 0);
    r.app.selection = vec![vid(0, 0)];
    r.app.timeline.video[0].locked = true;
    let was = r.app.timeline.clone();
    r.app.timeline_mon.playhead = 5 * SEC;
    for k in [Key::W, Key::Q] {
        key(&mut r, k, Modifiers::NONE);
        assert_eq!(r.app.timeline, was);
    }
}

/// Paste Insert onto a locked track opens no room for what can't be pasted.
#[test]
fn paste_insert_on_a_locked_track_does_nothing() {
    let mut r = rig("locked-insert");
    put(&mut r, 3, 0, (0, 4), 0, 0);
    put(&mut r, 2, 5, (0, 4), 0, 0);
    r.app.selection = vec![vid(0, 0)];
    let ctx = r.ctx().clone();
    r.app.copy_clips(&ctx);
    r.app.timeline.video[0].locked = true;
    let was = r.app.timeline.clone();
    r.app.timeline_mon.playhead = 4 * SEC;
    r.app.paste_clips(true);
    assert_eq!(r.app.timeline, was);
}

/// Ripple Overwrite with a clip that only has sound leaves the picture alone.
#[test]
fn ripple_overwrite_with_sound_keeps_the_picture() {
    let mut r = rig("ripple-sound");
    put(&mut r, 1, 0, (0, 4), 0, 0);
    r.app.source = Some(r.app.media[2].path.clone());
    r.app.source_marks = (Some(0), Some(4 * SEC));
    r.app.timeline_mon.playhead = SEC;
    key(&mut r, Key::F10, Modifiers::SHIFT);
    assert_eq!((row(&r, Kind::Video, 0), row(&r, Kind::Audio, 0)), (vec![(1, 0.0, 4.0)], vec![(2, 0.0, 4.0)]));
}

/// Source edits keep going to the same track when one below it is deleted, and stepping up stops at the top one.
#[test]
fn the_destination_stays_on_its_track() {
    let mut r = rig("dest");
    r.app.add_track(Kind::Video);
    r.app.add_track(Kind::Video);
    r.app.timeline.video[1].name = "Mine".into();
    r.app.dest = [Some(1), Some(0)];
    r.step(vec![]);
    let v1 = r.find("Video 1");
    let press = |pressed| egui::Event::PointerButton { pos: v1, button: egui::PointerButton::Secondary, pressed, modifiers: Modifiers::NONE };
    r.step(vec![egui::Event::PointerMoved(v1)]);
    r.step(vec![press(true)]);
    r.step(vec![press(false)]);
    r.step(vec![]);
    r.click_text("Delete Track");
    assert_eq!((r.app.timeline.video.len(), r.app.timeline.video[0].name.as_str()), (2, "Mine"));
    assert_eq!(r.app.destinations()[0], Some(0));
    r.app.add_subtitle_track();
    let ctx = r.ctx().clone();
    for want in [1, 1] {
        r.app.run_action("dest_up", &ctx);
        assert_eq!(r.app.destinations()[0], Some(want));
    }
    r.app.timeline.video[0].locked = true;
    r.app.run_action("dest_down", &ctx);
    assert_eq!(r.app.destinations()[0], Some(1));
}

/// After undoing a transition, Delete works on In to Out the first time.
#[test]
fn an_undone_transition_isnt_selected() {
    let mut r = rig("stale-cut");
    r.app.show_inspector = false;
    put(&mut r, 0, 0, (0, 4), 0, 0);
    put(&mut r, 1, 4, (0, 4), 0, 0);
    r.app.selection.clear();
    r.app.timeline_mon.playhead = 4 * SEC;
    key(&mut r, Key::T, Modifiers::CTRL | Modifiers::COMMAND);
    assert!(r.app.cut_sel.is_some());
    r.app.undo();
    (r.app.timeline.mark_in, r.app.timeline.mark_out) = (Some(SEC), Some(2 * SEC));
    r.step(vec![]);
    key(&mut r, Key::Backspace, Modifiers::NONE);
    assert_eq!(row(&r, Kind::Video, 0), [(0, 0.0, 1.0), (0, 2.0, 4.0), (1, 4.0, 8.0)]);
}

/// Match Frame finds the picture under a caption.
#[test]
fn match_frame_looks_under_captions() {
    let mut r = rig("match-caption");
    put(&mut r, 1, 0, (2, 8), 0, 0);
    captions(&mut r);
    r.app.timeline_mon.playhead = SEC;
    key(&mut r, Key::F, Modifiers::NONE);
    assert_eq!((r.app.source.clone(), r.app.source_mon.playhead), (Some(r.app.media[1].path.clone()), 3 * SEC), "{}", r.app.status);
}

/// Moving clips up takes no caption off its subtitle track.
#[test]
fn captions_stay_among_the_subtitles() {
    let mut r = rig("captions-stay");
    put(&mut r, 3, 0, (0, 4), 0, 0);
    r.app.add_track(Kind::Video);
    let st = captions(&mut r);
    let was = r.app.timeline.clone();
    let ctx = r.ctx().clone();
    r.app.selection = vec![vid(st, 0)];
    r.app.run_action("move_up", &ctx);
    assert_eq!(r.app.timeline, was);
    r.app.selection = vec![vid(st, 0), vid(0, 0)];
    r.app.run_action("move_up", &ctx);
    assert!(r.app.timeline.video.iter().all(|t| t.clips.iter().all(|c| c.caption == t.subtitle.is_some())), "{:?}", r.app.timeline.video.iter().map(|t| t.clips.len()).collect::<Vec<_>>());
}

/// A gap selected on a track that's then locked stays open.
#[test]
fn a_gap_on_a_locked_track_stays() {
    let mut r = rig("locked-gap");
    put(&mut r, 3, 2, (0, 4), 0, 0);
    r.app.selection.clear();
    r.app.gap_sel = Some((Kind::Video, 0, 0, 2 * SEC));
    r.app.timeline.video[0].locked = true;
    let was = r.app.timeline.clone();
    key(&mut r, Key::Delete, Modifiers::NONE);
    assert!(r.app.timeline == was);
}

/// A right-click selects clips on locked tracks too; Freeze Frame and Link Clips leave those as they are.
#[test]
fn freezing_and_linking_leave_locked_clips() {
    let mut r = rig("locked-freeze");
    put(&mut r, 0, 0, (0, 4), 0, 0);
    put(&mut r, 1, 5, (0, 4), 0, 0);
    r.app.timeline.video[0].locked = true;
    let was = r.app.timeline.video.clone();
    r.app.selection = vec![vid(0, 0), vid(0, 5)];
    r.app.timeline_mon.playhead = SEC;
    let ctx = r.ctx().clone();
    r.app.run_action("freeze", &ctx);
    r.app.link_selected(true);
    assert!(r.app.timeline.video == was);
}

/// Clips, captions and transitions narrower than a pixel are drawn without a crash.
#[test]
fn tiny_clips_are_drawn() {
    let mut r = rig("tiny");
    let frame = r.app.fps().time_of(1);
    for i in 0..3 {
        assert!(r.app.place_media(0, 0, frame, i * frame, false, Some(0), Some(0)), "{}", r.app.status);
    }
    r.app.timeline_mon.playhead = frame;
    r.app.add_transition(&[Kind::Video, Kind::Audio]);
    let ctx = r.ctx().clone();
    r.app.run_action("select_all", &ctx);
    for pps in [2.0, 10.0, 20.0, 30.0, 45.0] {
        r.app.pps = pps;
        r.step(vec![]);
    }
}

/// With only an In, past the length a photo usually has (as when a long one was cut), dragging it out of the source
/// viewer does nothing instead of crashing.
#[test]
fn a_photo_marked_late_can_be_dragged() {
    let mut r = rig("late-photo");
    r.app.source = Some(r.app.media[3].path.clone());
    r.app.source_marks = (Some(10 * SEC), None);
    let was = r.app.timeline.clone();
    r.step(vec![]);
    let to = egui::pos2(x(1.0), r.find("V1").y);
    for from in [500.0, 700.0] {
        r.drag(egui::pos2(from, 250.0), to);
    }
    assert!(r.app.timeline == was && r.app.status.contains("no known duration"), "{}", r.app.status);
}

/// Pictures from two tracks and the captions over them, pasted where there's one track: the new one pushes the subtitles
/// up, and the captions go along.
#[test]
fn captions_pasted_with_pictures_stay_on_their_track() {
    let mut r = rig("paste-both");
    put(&mut r, 0, 0, (0, 2), 0, 0);
    put(&mut r, 1, 0, (0, 2), 1, 1);
    let top = captions(&mut r);
    let all = [vid(0, 0), vid(1, 0), ClipRef { kind: Kind::Video, track: top, start: 0 }];
    r.app.clip_board = r.app.timeline.copy(&all);
    r.app.timeline = Default::default();
    put(&mut r, 0, 0, (0, 2), 0, 0);
    r.app.add_subtitle_track();
    r.app.timeline_mon.playhead = 4 * SEC;
    r.app.paste_clips(false);
    let t = &r.app.timeline;
    assert_eq!(t.video.iter().map(|t| (t.subtitle.is_some(), t.clips.iter().filter(|c| c.caption).count(), t.clips.len())).collect::<Vec<_>>(), [(false, 0, 2), (false, 0, 1), (true, 1, 1)]);
}

/// Effects and Ctrl+T are for the clips under the subtitles, and one undo takes them back.
#[test]
fn subtitles_stay_out_of_effects_and_transitions() {
    let mut r = rig("subtitle-effects");
    put(&mut r, 0, 0, (0, 5), 0, 0);
    let top = captions(&mut r);
    let cap = r.app.timeline.video[top].clips[0].clone();
    let caption = ClipRef { kind: Kind::Video, track: top, start: cap.start };
    let was = r.app.timeline.clone();
    r.app.selection = vec![vid(0, 0), caption];
    r.app.undo.clear();
    r.app.apply_effect(super::effects::library().iter().position(|i| i.name == "Sharpen").unwrap());
    assert!(r.app.timeline != was && r.app.undo.len() == 1);
    assert!(r.app.timeline.video[top].clips[0] == cap);
    r.app.selection.clear();
    let edge = r.app.nearest_edge(Kind::Video, cap.end()).unwrap();
    assert_eq!(edge.0.track, 0);
}

/// A name being typed and picked keys belong to the timeline they were on.
#[test]
fn another_timeline_starts_with_nothing_picked() {
    let mut r = rig("switch-clean");
    r.app.timelines.push(crate::project::NamedTimeline::new("Other", 0));
    r.app.tl_undo.push(Default::default());
    r.app.renaming = Some((Kind::Audio, 0, "Voices".into()));
    r.app.node_rename = Some((1, "Sky".into()));
    r.app.key_sel = vec![(1, vec![], 0)];
    r.app.switch_timeline(1);
    assert!(r.app.renaming.is_none() && r.app.node_rename.is_none() && r.app.key_sel.is_empty());
}

/// Locking a track lets go of the clips and the transition picked on it, so Delete can't take them.
#[test]
fn locking_lets_go_of_what_was_picked() {
    let mut r = rig("lock-picked");
    put(&mut r, 0, 0, (0, 5), 0, 0);
    r.app.timeline_mon.playhead = 5 * SEC;
    r.app.selection.clear();
    r.app.add_transition(&[Kind::Video]);
    assert!(r.app.cut_sel.is_some());
    r.app.timeline.video[0].locked = true;
    let was = r.app.timeline.clone();
    r.step(vec![]);
    assert!(r.app.cut_sel.is_none());
    r.app.delete_selected(false);
    assert!(r.app.timeline == was);
}

/// Rows drawn for a track that has just gone: the first sound track deleted, a group dragged up to a new track and back.
#[test]
fn tracks_can_go_while_they_are_drawn() {
    let mut r = rig("fewer");
    r.app.add_track(Kind::Audio);
    r.step(vec![]);
    let a1 = r.find("Audio 1");
    r.step(vec![egui::Event::PointerMoved(a1)]);
    for pressed in [true, false] {
        r.step(vec![egui::Event::PointerButton { pos: a1, button: egui::PointerButton::Secondary, pressed, modifiers: Modifiers::NONE }]);
    }
    r.step(vec![]);
    r.click_text("Delete Track");
    assert_eq!(r.app.timeline.audio.len(), 1);
}

#[test]
fn a_group_goes_up_to_a_new_track_and_back() {
    let mut r = rig("up-and-back");
    (r.app.pps, r.app.scroll, r.app.prefs.snapping) = (60.0, 0.0, false);
    put(&mut r, 3, 0, (0, 3), 0, 0);
    put(&mut r, 3, 0, (0, 3), 1, 0);
    r.step(vec![]);
    r.app.selection = vec![vid(0, 0), vid(1, 0)];
    let (v1, v2) = (egui::pos2(x(1.5), r.find("V1").y), egui::pos2(x(1.5), r.find("V2").y));
    let press = |pressed| egui::Event::PointerButton { pos: v1, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
    r.step(vec![egui::Event::PointerMoved(v1)]);
    r.step(vec![press(true)]);
    r.step(vec![egui::Event::PointerMoved(v2)]);
    // It stays there while the pointer does.
    for _ in 0..4 {
        r.step(vec![]);
        assert_eq!(r.app.timeline.video.len(), 3);
    }
    let v1 = egui::pos2(v1.x, r.find("V1").y); // the new track moved it
    r.step(vec![egui::Event::PointerMoved(v1)]);
    r.step(vec![egui::Event::PointerMoved(v1)]);
    r.step(vec![press(false)]);
    r.step(vec![]);
    assert_eq!(r.app.timeline.video.len(), 2);
}

/// Every timeline command at random, on a timeline with subtitles, linked and locked clips, speeds and transitions: none
/// changes a locked track, and Undo and Redo give back exactly what was there, one step for each.
#[test]
fn random_commands_undo_and_redo_exactly() {
    let mut r = rig("random");
    r.app.show_inspector = false;
    let ctx = r.ctx().clone();
    let mut seed = 0x9E3779B97F4A7C15u64;
    let mut rnd = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n.max(1) as u64) as usize
    };
    const ACTIONS: [&str; 51] = [
        "split", "clear_marks", "mark_in", "mark_out", "mark_clip", "mark_selection", "insert", "overwrite", "append", "replace", "on_top", "ripple_overwrite", "fit_to_fill", "delete", "ripple_delete", "close_gaps",
        "marker", "select_all", "select_forward", "select_backward", "select_at", "select_forward_track", "toggle_clip", "add_transition", "add_transition_video", "add_transition_audio", "copy", "cut", "ripple_cut", "paste",
        "paste_insert", "paste_attributes", "trim_start", "trim_end", "nudge_left_5", "nudge_right", "join", "swap_left", "swap_right", "dest_up", "dest_down", "move_up", "move_down", "freeze", "match_frame", "deselect", "new_compound", "decompose", "select_edit", "edit_side", "extend_edit",
    ];
    let n: usize = std::env::var("FUZZ").map_or(150, |v| v.parse().unwrap());
    let (mut moved, mut tried) = (0, 0);
    for round in 0..n {
        r.app.timeline = Default::default();
        (r.app.undo, r.app.redo) = Default::default();
        (r.app.selection, r.app.dest) = (Vec::new(), [Some(0); 2]);
        r.app.let_go();
        r.app.source = Some(r.app.media[0].path.clone());
        put(&mut r, 0, 0, (0, 5), 0, 0);
        put(&mut r, 1, 5, (2, 8), 0, 0);
        put(&mut r, 2, 0, (0, 20), 0, 1);
        if round % 3 > 0 {
            captions(&mut r);
        }
        r.app.undo.clear();
        let mut log: Vec<String> = Vec::new();
        let mut states = vec![r.app.timeline.clone()];
        for _ in 0..30 {
            let mut all: Vec<ClipRef> = Vec::new();
            for kind in [Kind::Video, Kind::Audio] {
                for (track, t) in r.app.timeline.tracks(kind).iter().enumerate() {
                    all.extend(t.clips.iter().map(|c| ClipRef { kind, track, start: c.start }));
                }
            }
            match rnd(6) {
                0 => r.app.selection.clear(),
                1 | 2 if !all.is_empty() => {
                    r.app.selection = (0..1 + rnd(2)).map(|_| all[rnd(all.len())]).collect();
                    r.app.selection.dedup();
                    r.app.timeline.solo.0 = rnd(4) == 0;
                }
                _ => {}
            }
            r.app.timeline_mon.playhead = r.app.fps().time_of(rnd(500) as i64);
            let (a, b) = (rnd(8) as i64, 1 + rnd(3) as i64);
            r.app.source_marks = (Some(a * SEC), (rnd(3) > 0).then_some((a + b).min(10) * SEC));
            r.app.source = Some(r.app.media[rnd(4)].path.clone());
            r.app.source_focus = false;
            let was = r.app.timeline.clone();
            let id = match rnd(17) {
                0 => {
                    let kind = if rnd(2) == 0 { Kind::Video } else { Kind::Audio };
                    let i = rnd(r.app.timeline.tracks(kind).len());
                    let t = &mut r.app.timeline.tracks_mut(kind)[i];
                    if rnd(2) == 0 { t.locked = !t.locked } else { t.no_auto = !t.no_auto }
                    r.app.commit(was.clone());
                    r.step(vec![]); // lets go of what was picked on it
                    "lock"
                }
                1 => {
                    let speed = [0.5, 2.0, -1.0, 1.0][rnd(4)];
                    r.app.prefs.ripple_speed = rnd(2) == 0;
                    let refs = r.app.selection.clone();
                    match rnd(4) {
                        0 => r.app.speed_ramp(&refs, &[0.5, 2.0, 0.7]),
                        1 => r.app.add_speed_point(&refs),
                        2 => {
                            r.app.prefs.ripple_duration = rnd(2) == 0;
                            r.app.change_duration(["1:00", "7:10", "+20", "-2:00"][rnd(4)]);
                        }
                        _ => r.app.change_speed(&refs, speed),
                    }
                    "speed"
                }
                2 => {
                    let i = super::effects::library().iter().position(|i| i.name == "Lower Third").unwrap();
                    let at = r.app.timeline_mon.playhead;
                    r.app.place_generated(i, at, r.app.generated_len(), None);
                    "title"
                }
                3 => {
                    r.app.add_track(if rnd(2) == 0 { Kind::Video } else { Kind::Audio });
                    "add track"
                }
                4 => {
                    r.app.link_selected(rnd(2) == 0);
                    "link"
                }
                5..=7 => {
                    // The pointer, with any tool and keys, from anywhere on the tracks to anywhere else.
                    (r.app.pps, r.app.scroll, r.app.tl_glide) = (40.0, 0.0, None);
                    r.app.tool = [super::Tool::Select, super::Tool::Trim, super::Tool::Blade][rnd(3)];
                    let mut at = || egui::pos2(x(rnd(20) as f32), 500.0 + rnd(340) as f32);
                    let (from, to) = (at(), at());
                    let keys = Modifiers { alt: rnd(3) == 0, shift: rnd(4) == 0, ..Modifiers::NONE };
                    drag_held(&mut r, keys, from, if rnd(3) == 0 { egui::pos2(to.x, from.y) } else { to });
                    r.app.tool = super::Tool::Select;
                    "drag"
                }
                _ => {
                    let id = ACTIONS[rnd(ACTIONS.len())];
                    if id == "paste_attributes" {
                        r.app.paste_attributes(crate::timeline::Attributes { speed: rnd(2) == 0, fades: rnd(2) == 0, inspector: rnd(2) == 0, ..Default::default() });
                    } else {
                        r.app.run_action(id, &ctx);
                    }
                    id
                }
            };
            log.push(format!("{id} at {:.2}, selected {:?}: {}", r.app.timeline_mon.playhead as f64 / SEC as f64, r.app.selection, r.app.status));
            let why = || format!("round {round}\n{}", log.join("\n"));
            r.app.dialog = None;
            if rnd(6) == 0 {
                r.step(vec![]);
            }
            let now = r.app.timeline.clone();
            if id == "drag" { tried += 1; moved += (now != was) as usize; }
            assert_eq!(r.app.undo.len(), states.len() - 1 + (now != was) as usize, "steps for {id}: {}", why());
            if now != was {
                states.push(now.clone());
            }
            if id != "lock" {
                for old in was.video.iter().chain(&was.audio).filter(|t| t.locked) {
                    // Whose halves belong together isn't theirs alone.
                    let bare = |t: &crate::timeline::Track| t.clips.iter().map(|c| crate::timeline::Clip { link: 0, ..c.clone() }).collect::<Vec<_>>();
                    assert!(now.video.iter().chain(&now.audio).any(|t| bare(t) == bare(old)), "a locked track changed: {}", why());
                }
            }
            let top = now.video.iter().rposition(|t| t.subtitle.is_none());
            let first = now.video.iter().position(|t| t.subtitle.is_some());
            assert!(first.is_none() || first > top, "a track over the subtitles: {}", why());
            for t in now.video.iter().chain(&now.audio) {
                assert!(t.clips.windows(2).all(|w| w[0].end() <= w[1].start), "clips overlap: {}", why());
                assert!(t.clips.iter().all(|c| c.len() > 0 && c.start >= 0 && c.src_in >= 0), "an impossible clip: {}", why());
                assert!(t.subtitle.is_none() || t.clips.iter().all(|c| c.caption), "a picture among the subtitles: {}", why());
            }
        }
        for s in states.iter().rev().skip(1) {
            r.app.undo();
            assert!(r.app.timeline == *s, "undo, round {round}\n{}", log.join("\n"));
        }
        for s in &states[1..] {
            r.app.redo();
            assert!(r.app.timeline == *s, "redo, round {round}\n{}", log.join("\n"));
        }
    }
    println!("{moved} of {tried} drags did something");
}

/// Picking edits and trimming them with keys.
/// The picked edit is where sound transitions go too, the first clip gets back what was rippled off its start, and the
/// Sound page picks only what it shows.
#[test]
fn picked_edits_count_for_sound_and_at_the_start() {
    let mut r = rig("edit-point-sound");
    let ctx = r.ctx().clone();
    put(&mut r, 0, 0, (0, 4), 0, 0);
    put(&mut r, 1, 4, (0, 4), 0, 0);
    let press = |r: &mut Rig, ids: &[&str]| ids.iter().for_each(|id| { r.app.run_action(id, &ctx); r.step(vec![]); });
    r.app.timeline_mon.playhead = 4 * SEC;
    press(&mut r, &["select_edit"]);
    r.app.timeline_mon.playhead = 8 * SEC;
    r.step(vec![]);
    press(&mut r, &["add_transition_audio"]);
    let faded = |r: &Rig| r.app.timeline.audio[0].clips.iter().map(|c| (c.trans_in.is_some(), c.trans_out.is_some())).collect::<Vec<_>>();
    assert_eq!(faded(&r), [(false, false), (true, false)]);
    press(&mut r, &["undo"]);
    let was = r.app.timeline.clone();
    r.app.timeline_mon.playhead = 0;
    r.app.tool = super::Tool::Trim;
    press(&mut r, &["deselect", "select_edit", "nudge_right"]);
    assert!(r.app.timeline != was);
    press(&mut r, &["nudge_left"]);
    let spots = |t: &crate::timeline::Timeline| t.video[0].clips.iter().chain(&t.audio[0].clips).map(|c| [c.start, c.src_in, c.src_out]).collect::<Vec<_>>();
    assert_eq!(spots(&r.app.timeline), spots(&was), "{}", r.app.status);
    // Pictures alone aren't on the Sound page.
    r.app.timeline.audio[0].clips.clear();
    r.app.page = super::Page::Sound;
    press(&mut r, &["deselect", "select_edit"]);
    assert!(r.app.edit_point().is_none());
}

#[test]
fn edits_are_picked_and_trimmed_with_keys() {
    let mut r = rig("edit-point");
    let ctx = r.ctx().clone();
    put(&mut r, 0, 0, (0, 4), 0, 0);
    put(&mut r, 1, 4, (2, 6), 0, 0);
    r.app.timeline_mon.playhead = 9 * SEC / 2;
    let f = r.app.fps().time_of(1);
    let near = |a: i64, b: i64| (a - b).abs() < 10;
    let shape = |r: &Rig| r.app.timeline.video[0].clips.iter().map(|c| [c.start, c.end(), c.src_in]).collect::<Vec<_>>();
    let press = |r: &mut Rig, ids: &[&str]| ids.iter().for_each(|id| { r.app.run_action(id, &ctx); r.step(vec![]); });
    let is = |r: &Rig, want: [[i64; 3]; 2]| assert!(shape(r).iter().flatten().zip(want.iter().flatten()).all(|(a, b)| near(*a, *b)), "{:?} {want:?}", shape(r));
    let (was, steps) = (r.app.timeline.clone(), r.app.undo.len());
    // V: the cut rolls, picture and sound.
    press(&mut r, &["select_edit", "nudge_right"]);
    is(&r, [[0, 4 * SEC + f, 0], [4 * SEC + f, 8 * SEC, 2 * SEC + f]]);
    assert_eq!(r.app.timeline.audio[0].clips[1].start, r.app.timeline.video[0].clips[1].start);
    press(&mut r, &["nudge_left"]);
    is(&r, [[0, 4 * SEC, 0], [4 * SEC, 8 * SEC, 2 * SEC]]);
    // Only the clip before: a gap that closes again, the edit picked all along.
    press(&mut r, &["edit_side", "nudge_left"]);
    is(&r, [[0, 4 * SEC - f, 0], [4 * SEC, 8 * SEC, 2 * SEC]]);
    press(&mut r, &["nudge_right"]);
    assert_eq!(r.app.edit_point().map(|e| e.1), Some(super::cutting::Side::Left));
    is(&r, [[0, 4 * SEC, 0], [4 * SEC, 8 * SEC, 2 * SEC]]);
    // Only the clip after; with the trim tool what follows comes along.
    press(&mut r, &["edit_side", "nudge_right"]);
    is(&r, [[0, 4 * SEC, 0], [4 * SEC + f, 8 * SEC, 2 * SEC + f]]);
    press(&mut r, &["nudge_left", "edit_side", "edit_side"]);
    r.app.tool = super::Tool::Trim;
    press(&mut r, &["nudge_right"]);
    is(&r, [[0, 4 * SEC + f, 0], [4 * SEC + f, 8 * SEC + f, 2 * SEC]]);
    r.app.tool = super::Tool::Select;
    assert_eq!(r.app.undo.len(), steps + 7);
    (0..7).for_each(|_| r.app.undo());
    assert!(r.app.timeline == was);
    // The playhead can move with it picked, then E takes it there. A clip picked, or a locked track, lets it go.
    r.app.prefs.follow_selection = true;
    r.app.timeline_mon.playhead = 7 * SEC / 2;
    r.step(vec![]);
    press(&mut r, &["deselect", "select_edit"]);
    r.app.timeline_mon.playhead = 5 * SEC;
    r.step(vec![]);
    press(&mut r, &["extend_edit"]);
    is(&r, [[0, 5 * SEC, 0], [5 * SEC, 8 * SEC, 3 * SEC]]);
    (r.app.timeline.mark_in, r.app.timeline.mark_out) = (Some(0), Some(SEC));
    let now = r.app.timeline.clone();
    press(&mut r, &["delete"]);
    assert!(r.app.timeline == now && r.app.edit_point().is_some());
    r.app.timeline.video[0].locked = true;
    r.step(vec![]);
    r.app.timeline.video[0].locked = false;
    assert!(r.app.edit_point().is_none());
}

/// The index lists, finds and goes to clips and markers; smart bins show what fits.
#[test]
fn index_and_smart_bins_find_things() {
    use super::index::Item;
    use crate::project::{Rule, SmartBin, Test};
    let mut r = rig("index");
    put(&mut r, 0, 0, (1, 5), 0, 0);
    put(&mut r, 1, 100, (0, 6), 0, 0);
    r.app.timeline.markers.push(crate::timeline::Marker { t: 3 * SEC, name: "here".into(), note: String::new(), color: 0, len: 0 });
    r.app.panels.index = true;
    r.step(vec![]);
    let all = r.app.index_items();
    assert_eq!((all.len(), all[2]), (5, (3, Item::Marker(0))), "{all:?}");
    r.app.index_search = "v1".into();
    assert_eq!(r.app.index_items().iter().map(|a| a.0).collect::<Vec<_>>(), [1, 4]);
    r.app.index_search.clear();
    (r.app.pps, r.app.scroll, r.app.prefs.follow_selection, r.app.prefs.animations) = (40.0, 0.0, true, false);
    let steps = r.app.undo.len();
    let at = r.find("4");
    r.drag(at, at);
    (0..2).for_each(|_| r.step(vec![]));
    assert!((r.app.timeline_mon.playhead, r.app.selection.len(), r.app.undo.len()) == (100 * SEC, 2, steps) && r.app.scroll > 50.0, "{:?} {}", r.app.selection, r.app.scroll);
    r.app.timeline.audio[0].locked = true;
    r.app.index_go(all[1].1);
    r.step(vec![]);
    assert!(r.app.timeline_mon.playhead == 0 && r.app.selection.is_empty());

    let whole = r.app.pool_items();
    r.app.smart_bins.push(SmartBin { name: "Unused".into(), any: false, rules: vec![Rule { not: true, test: Test::Used }] });
    r.app.selected_media = Some(0);
    let click = |r: &mut Rig, t: &str| { let at = r.find(t); r.drag(at, at); };
    click(&mut r, "Unused");
    assert_eq!((r.app.smart_bin, r.app.pool_items()), (Some(0), whole.iter().copied().filter(|i| *i > 1).collect::<Vec<_>>()));
    assert!(r.app.pool_selected().is_empty());
    r.app.new_timeline("Other"); // the clips of the one that isn't open count too
    assert_eq!(r.app.pool_items().len(), whole.len() - 2);
    r.app.dialog = Some(super::Dialog::SmartBin { index: None, bin: SmartBin { name: "Films".into(), any: true, rules: vec![Rule { not: false, test: Test::Name("x".into()) }, Rule { not: false, test: Test::Size(1280) }, Rule { not: false, test: Test::Rate((25, 1)) }] } });
    (0..2).for_each(|_| r.step(vec![]));
    key(&mut r, Key::Enter, Modifiers::NONE);
    assert_eq!((r.app.smart_bin, r.app.smart_bins.len()), (Some(1), 2));
    click(&mut r, "Master");
    assert_eq!((r.app.smart_bin, r.app.pool_items().len()), (None, whole.len()));
}

/// Scene cuts, silence, dynamic zoom and smooth slow motion on a real file, up to the finished picture.
#[test]
fn cuts_made_by_the_app_work_end_to_end() {
    // Three scenes of a second each (moving, still, moving) and a tone that pauses from 1.2 to 2.2 s.
    let Some(path) = crate::ff::tests::make("three scenes.mp4", &["-f", "lavfi", "-i", "testsrc2=s=640x360:r=30:d=1[a];smptebars=s=640x360:r=30:d=1[b];mandelbrot=s=640x360:r=30,trim=duration=1,setsar=1[c];[a][b][c]concat=n=3", "-f", "lavfi", "-i", "sine=duration=3,volume=0:enable='between(t,1.2,2.2)'", "-c:v", "libx264", "-bf", "0", "-pix_fmt", "yuv420p"]) else {
        return eprintln!("FFmpeg not installed: skipped");
    };
    let mut r = Rig::new(&std::env::temp_dir().join("rustcut-test").join("cutting-library"));
    fn wait(r: &mut Rig, what: &str, done: fn(&super::App) -> bool) {
        let t0 = std::time::Instant::now();
        while !done(&r.app) {
            assert!(t0.elapsed().as_secs() < 60, "{what} never finished: {}", r.app.status);
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    r.app.page = Page::Edit;
    r.app.import(vec![path], super::Then::Append);
    wait(&mut r, "the import", |a| !a.timeline.is_empty());
    let (v, a) = (ClipRef { kind: Kind::Video, track: 0, start: 0 }, ClipRef { kind: Kind::Audio, track: 0, start: 0 });
    let whole = r.app.timeline.clone();
    wait(&mut r, "the waveform", |a| a.waves.values().any(|w| !w.is_empty()));

    let ctx = r.ctx().clone();
    r.app.split_at_scenes(&[v], &ctx);
    wait(&mut r, "looking for scenes", |a| a.scenes.is_none());
    let thirds = vec![(0, 0.0, 1.0), (0, 1.0, 2.0), (0, 2.0, 3.0)];
    assert_eq!((row(&r, Kind::Video, 0), row(&r, Kind::Audio, 0)), (thirds.clone(), thirds), "{}", r.app.status);
    r.app.undo();
    assert_eq!(r.app.timeline, whole, "one undo step");
    // Backwards the scenes come the other way round; stopping cuts nothing.
    r.app.change_speed(&[v], -0.5);
    r.app.split_at_scenes(&[v], &ctx);
    wait(&mut r, "looking for scenes", |a| a.scenes.is_none());
    assert_eq!(row(&r, Kind::Video, 0), vec![(0, 0.0, 2.0), (0, 2.0, 4.0), (0, 4.0, 6.0)], "{}", r.app.status);
    r.app.undo();
    r.app.undo();
    r.app.split_at_scenes(&[v], &ctx);
    r.app.split_at_scenes(&[v], &ctx);
    assert!(r.app.scenes.is_none() && r.app.timeline == whole);

    // Silence, through the window.
    r.app.prefs.silence = super::cutting::Silence { db: -35.0, min: 0.5, pad: 0.1, close: true };
    r.app.dialog = Some(super::Dialog::Silence(vec![a]));
    r.step(vec![]);
    r.step(vec![]);
    let parts = r.app.silent(&[a]).unwrap();
    let gone = (parts[0].1[0].1 - parts[0].1[0].0) as f64 / SEC as f64;
    assert!(parts.len() == 1 && parts[0].1.len() == 1 && (gone - 0.8).abs() < 0.07, "{parts:?}");
    r.find(&format!("Silent parts: 1, together {gone:.1} s"));
    key(&mut r, Key::Enter, Modifiers::NONE);
    let left = r.app.timeline.duration() as f64 / SEC as f64;
    assert!((left - 2.2).abs() < 0.07 && r.app.dialog.is_none(), "{left} {}", r.app.status);
    assert_eq!(row(&r, Kind::Video, 0), row(&r, Kind::Audio, 0));
    assert_eq!(row(&r, Kind::Video, 0).len(), 2);
    r.app.undo();
    assert_eq!(r.app.timeline, whole);
    r.app.prefs.silence.close = false;
    r.app.remove_silence(&[a]);
    assert_eq!((r.app.timeline.duration(), row(&r, Kind::Video, 0).len()), (whole.duration(), 2), "a gap is left");
    r.app.undo();
    r.app.timeline.video[0].locked = true;
    r.app.remove_silence(&[a]);
    assert_eq!(row(&r, Kind::Audio, 0).len(), 1, "the picture can't follow, so the sound stays");
    r.app.timeline.video[0].locked = false;

    // Dynamic zoom: at the end of the still scene a corner fills the picture, the same in viewer and render.
    let still = |r: &Rig, t: i64| {
        let (p, fps) = (r.app.output_program(), r.app.fps());
        std::thread::spawn(move || crate::player::still(&p, t, (640, 360), fps).unwrap()).join().unwrap()
    };
    let px = |f: &crate::player::Frame, x: usize, y: usize| f.rgba[(y * f.width + x) * 4..][..3].to_vec();
    r.app.split_at(SEC);
    r.app.split_at(2 * SEC);
    let bars = ClipRef { start: SEC, ..v };
    let plain = still(&r, SEC + SEC / 2);
    r.app.timeline.get_mut(bars).unwrap().zoom = Some(crate::timeline::Zoom { from: ([0.5; 2], 1.0), to: ([0.0, 0.0], 2.0), ease: false });
    let (first, last) = (still(&r, SEC), still(&r, 2 * SEC - SEC / 30));
    assert_eq!(px(&first, 320, 100), px(&plain, 320, 100), "it starts with the whole picture");
    // The last frame is one thirtieth short of the end.
    for (x, y) in [(60, 60), (200, 80), (420, 120), (600, 100)] {
        let near = |a: &[u8], b: &[u8]| a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) < 12);
        assert!(near(&px(&last, x, y), &px(&plain, x / 2, y / 2)), "{x},{y}: {:?} {:?}", px(&last, x, y), px(&plain, x / 2, y / 2));
    }
    r.app.selection = vec![bars];
    r.step(vec![]);
    r.step(vec![]);
    r.app.undo();
    r.app.undo();

    // Slow motion: between two frames there's a mix of both, and only when asked for.
    r.app.change_speed(&[v], 0.25);
    let at = |r: &Rig, quarter: i64| still(r, r.app.fps().time_of(40 + quarter));
    let sum = |a: &crate::player::Frame, b: &crate::player::Frame| a.rgba.iter().zip(&b.rgba).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>();
    let (a0, a2, b0) = (at(&r, 0), at(&r, 2), at(&r, 4));
    assert_eq!(sum(&a0, &a2), 0, "repeated");
    let step = sum(&a0, &b0);
    r.app.timeline.get_mut(v).unwrap().rate.blend = true;
    let mix = at(&r, 2);
    let (from, to) = (sum(&a0, &mix), sum(&mix, &b0));
    assert!(step > 100_000 && from.abs_diff(to) < step / 10 && (from + to).abs_diff(step) < step / 10, "{from} + {to} of {step}");
    r.app.selection = vec![v];
    r.step(vec![]);
}

/// E takes the nearest cut or end to the playhead; a time can be typed.
#[test]
fn extend_edit_and_typed_times() {
    let mut r = rig("extend");
    put(&mut r, 0, 0, (0, 4), 0, 0);
    put(&mut r, 1, 4, (2, 6), 0, 0);
    r.app.selection.clear();
    r.app.timeline_mon.playhead = 5 * SEC;
    key(&mut r, Key::E, Modifiers::NONE);
    let rolled = vec![(0, 0.0, 5.0), (1, 5.0, 8.0)];
    assert_eq!((row(&r, Kind::Video, 0), row(&r, Kind::Audio, 0)), (rolled.clone(), rolled), "the cut rolls");
    r.app.timeline_mon.playhead = 9 * SEC;
    key(&mut r, Key::E, Modifiers::NONE);
    assert_eq!((row(&r, Kind::Video, 0)[1], row(&r, Kind::Audio, 0)[1]), ((1, 5.0, 9.0), (1, 5.0, 9.0)), "an end by itself gets longer");
    // With a clip selected it's one of that clip's, and it stays selected.
    r.app.selection = vec![ClipRef { kind: Kind::Video, track: 0, start: 5 * SEC }];
    r.app.timeline_mon.playhead = SEC;
    key(&mut r, Key::E, Modifiers::NONE);
    assert_eq!((row(&r, Kind::Video, 0)[1].1, r.app.selection[0].start), (2.0, 2 * SEC), "as far as the media goes");
    r.app.undo();
    r.app.undo();
    r.app.undo();
    assert_eq!(row(&r, Kind::Video, 0)[1], (1, 4.0, 8.0));

    let typed = |r: &mut Rig, text: &str| {
        key(r, Key::Equals, Modifiers::NONE);
        r.step(vec![]);
        r.step(vec![egui::Event::Text(text.into())]);
        key(r, Key::Enter, Modifiers::NONE);
        assert!(r.app.time_entry.is_none());
        r.app.timeline_mon.playhead
    };
    r.app.source_focus = false;
    assert_eq!((typed(&mut r, "2:00"), typed(&mut r, "+15"), typed(&mut r, "310"), typed(&mut r, "9900")), (2 * SEC, 25 * SEC / 10, 31 * SEC / 10 + SEC / 30 * 7 + 3, 8 * SEC));
    typed(&mut r, "e");
    assert_eq!(row(&r, Kind::Video, 0).len(), 2);
    assert!(r.app.status.contains("isn't a time"));
}

/// An update is offered once, isn't in the way when it's not wanted, and closes the app only after saving.
#[test]
fn an_update_is_offered_and_handed_over() {
    use crate::update::{self, Step};
    let set = |s: Step| *update::STEP.lock().unwrap() = s;
    let mut r = rig("update");
    let new = update::tests::offer();
    set(Step::Found(new.clone()));
    r.step(vec![]);
    r.step(vec![]);
    r.find("Update available");
    r.find("• Faster");
    r.click_text("Not Now");
    r.step(vec![]);
    assert!(r.app.dialog.is_none(), "asked once");
    r.app.dialog = Some(super::Dialog::Update);
    set(Step::Loading(new.clone(), 0.5));
    r.step(vec![]);
    r.step(vec![]);
    key(&mut r, Key::Escape, Modifiers::NONE);
    assert!(r.app.dialog.is_some(), "the progress stays in view");
    // A render is finished first; then the project is saved and the installer waits for the window to close.
    put(&mut r, 0, 0, (0, 4), 0, 0);
    assert!(r.app.edited());
    r.app.render = Some((Default::default(), 1, std::time::Instant::now(), Default::default()));
    set(Step::Ready(new, "setup.exe".into()));
    r.step(vec![]);
    assert!(update::INSTALL.lock().unwrap().is_none());
    r.app.render = None;
    r.step(vec![]);
    assert_eq!(update::INSTALL.lock().unwrap().take(), Some("setup.exe".into()));
    assert!(!r.app.edited() && *update::STEP.lock().unwrap() == Step::Idle, "{}", r.app.status);
}

/// The welcome lists what can be downloaded, starts nothing by itself here, and doesn't come back.
#[test]
fn the_first_start_says_hello_once() {
    let mut r = rig("welcome");
    assert!(!r.app.prefs.welcomed && r.app.prefs.fetch_ffmpeg);
    r.app.dialog = Some(super::Dialog::Welcome);
    r.step(vec![]);
    r.step(vec![]);
    for text in ["Welcome to RustCut", "FFmpeg", "Smart Mask models", "Transcription", "AI Upscale and slow motion", "NVIDIA Audio Effects"] {
        r.find(text);
    }
    r.click_text("Start Editing");
    assert!(r.app.dialog.is_none());
    if crate::ff::installed() {
        let ctx = r.ctx().clone();
        r.app.first_start(&ctx);
        assert!(r.app.prefs.welcomed && *crate::ff::STEP.lock().unwrap() == crate::ff::Step::Idle);
        r.app.dialog = None;
        r.app.first_start(&ctx);
        assert!(r.app.dialog.is_none());
        // Someone who had RustCut before the newest models hears of them, once.
        r.app.prefs.offered = 1;
        r.app.first_start(&ctx);
        assert_eq!(matches!(r.app.dialog, Some(super::Dialog::News)), !(crate::smart::UPSCALE.installed() && crate::smart::RIFE.installed()));
        r.app.dialog = None;
        r.app.first_start(&ctx);
        assert!(r.app.dialog.is_none());
    }
}

/// Transcribe: what it's called, its window, the captions it makes, and sharing their words out again.
#[test]
fn transcribing_makes_captions() {
    use crate::speech::{Job, Word};
    let mut r = rig("transcribe");
    r.app.open_transcribe();
    assert!(r.app.dialog.is_none() && r.app.status.contains("no sound"), "{}", r.app.status);
    put(&mut r, 0, 0, (0, 8), 0, 0);
    r.app.selection.clear();
    assert_eq!(r.app.transcribe_label(), "Transcribe Current Timeline");
    let sound = ClipRef { kind: Kind::Audio, track: 0, start: 0 };
    r.app.selection = vec![sound];
    assert_eq!(r.app.transcribe_label(), "Transcribe Selected Clips");
    r.app.run_action("transcribe", &r.ctx().clone());
    r.step(vec![]);
    for text in ["Transcribe Selected Clips", "Words at once", "Karaoke", "Word Pop"] {
        r.find(text);
    }
    if !crate::smart::SPEECH.installed() {
        r.find("Transcription"); // and where to get it
    }
    // A style and a way to share the words out; the picture of the style is its button.
    let p = r.find("Karaoke") - egui::vec2(0.0, 30.0);
    r.drag(p, p);
    wheel(&mut r, Modifiers::NONE, p, -2000.0);
    r.click_text("Few Words");
    assert_eq!((r.app.prefs.captions.split.words, r.app.prefs.captions.style.look.map(|l| l.keep)), (3, Some(true)));
    r.click_text("Cancel");
    assert!(r.app.dialog.is_none());

    // As if it had been listening.
    let words = "Welcome back to the channel. Today we cut a video.".split(' ').enumerate().map(|(i, w)| Word { start: SEC + i as i64 * SEC / 2, end: SEC + i as i64 * SEC / 2 + SEC * 4 / 10, text: w.into() }).collect::<Vec<_>>();
    let undo = r.app.undo.len();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    r.app.on_transcribed(0, Ok(words.clone()), &stop);
    r.step(vec![]);
    assert_eq!(r.app.timeline.video.len(), 1, "nobody asked for these");
    r.app.listening = Some(Job { stop: stop.clone(), percent: Default::default() });
    assert_eq!(r.app.transcribe_label(), "Stop Transcribing");
    r.app.on_transcribed(0, Ok(words), &stop);
    r.step(vec![]);
    let names = |r: &Rig| r.app.timeline.video[1].clips.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&r), ["Welcome back", "to the channel.", "Today we", "cut a video."]);
    let t = &r.app.timeline.video[1];
    assert!(t.subtitle.as_ref().unwrap().look.is_some() && t.clips[0].start == SEC && t.clips[0].words == [0, SEC / 2]);
    assert_eq!(r.app.undo.len(), undo + 1);
    // The word being said is drawn differently, and a corrected word keeps its time.
    let c = t.clips[0].clone();
    let comp = r.app.caption_comp(&t.clips[0]);
    let at = |s: i64| comp.render(crate::comp::Img::new(320, 180), s, None).px;
    assert!(at(SEC / 4) != at(SEC * 3 / 4));
    r.app.timeline.video[1].clips[0].name = "Welcome bach".into();
    assert_eq!(super::subtitles::times(&r.app.timeline.video[1].clips[0]), c.words);
    r.app.timeline.video[1].clips[0].name = "Welcome".into();
    assert_eq!(super::subtitles::times(&r.app.timeline.video[1].clips[0]), [0]);
    r.app.timeline.video[1].clips[0].name = c.name;

    // The inspector has it all; one word at a time from there.
    r.app.show_inspector = true;
    r.app.selection = vec![ClipRef { kind: Kind::Video, track: 1, start: SEC }];
    r.step(vec![]);
    r.step(vec![]);
    r.find("Track Style");
    r.click_text("Split Captions Again…");
    let p = r.find_all("One Word").pop().unwrap(); // the style in the inspector is behind the window
    r.drag(p, p);
    r.click_text("Split");
    assert_eq!(names(&r).len(), 10);
    assert!(r.app.timeline.video[1].clips.iter().enumerate().all(|(i, c)| c.start == SEC + i as i64 * SEC / 2), "{:?}", r.app.timeline.video[1].clips);
    r.app.undo();
    assert_eq!(names(&r).len(), 4);

    // Its own look for the track, kept with the project.
    let saved = serde_json::to_string(&r.app.timeline).unwrap();
    assert_eq!(serde_json::from_str::<crate::timeline::Timeline>(&saved).unwrap(), r.app.timeline);
}

/// The Transcribe button on a real recording (`VOICE`) with the real model (`RUSTCUT_MODEL`).
#[test]
#[ignore]
fn a_recording_is_transcribed_from_the_window() {
    let voice = std::env::var("VOICE").expect("VOICE: a recording of English speech");
    let mut r = Rig::new(&std::env::temp_dir().join("rustcut-test").join("edit-voice"));
    r.app.page = Page::Edit;
    r.app.import(vec![voice.into()], super::Then::Append);
    let wait = |r: &mut Rig, done: fn(&super::App) -> bool| {
        let t0 = std::time::Instant::now();
        while !done(&r.app) {
            assert!(t0.elapsed().as_secs() < 60, "{}", r.app.status);
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        r.step(vec![]);
    };
    wait(&mut r, |a| !a.timeline.is_empty());
    let clip = r.app.timeline.audio[0].clips[0].clone();
    // Only the second half, moved along the timeline: captions belong where its sound is now.
    r.app.timeline.audio[0].clips[0] = crate::timeline::Clip { src_in: clip.src_out / 2, start: 7 * SEC, ..clip };
    r.app.selection = vec![ClipRef { kind: Kind::Audio, track: 0, start: 7 * SEC }];
    let end = r.app.timeline.audio[0].clips[0].end();
    r.app.open_transcribe();
    (0..5).for_each(|_| r.step(vec![]));
    r.click_text("Transcribe");
    assert!(r.app.listening.is_some(), "{}", r.app.status);
    wait(&mut r, |a| a.listening.is_none() && a.transcript.is_none());
    let t = r.app.timeline.video.iter().find(|t| t.subtitle.is_some()).unwrap_or_else(|| panic!("{}", r.app.status));
    println!("{:?}", t.clips.iter().map(|c| (c.start as f64 / SEC as f64, &c.name)).collect::<Vec<_>>());
    assert!(t.clips.iter().any(|c| c.name.contains("watching")), "the end is missing");
    assert!(t.clips.len() > 2 && t.clips.iter().all(|c| c.start >= 7 * SEC && c.end() <= end + SEC));
}

/// Type a length for the selected clips: what follows moves along or not, linked halves change together, one undo step.
#[test]
fn clip_durations_are_typed() {
    let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
    let mut r = rig("duration");
    put(&mut r, 0, 0, (0, 5), 0, 0);
    put(&mut r, 1, 5, (0, 5), 0, 0);
    put(&mut r, 3, 10, (0, 5), 0, 0);
    let all = r.app.timeline.clone();
    r.app.undo.clear();
    let refs: Vec<ClipRef> = [0, 5].map(|t| ClipRef { kind: Kind::Video, track: 0, start: t * SEC }).to_vec();
    let go = |r: &mut Rig, refs: &[ClipRef], text: &str| {
        r.app.selection = refs.to_vec();
        key(r, Key::D, ctrl);
        assert!(matches!(r.app.dialog, Some(super::Dialog::ClipDuration(_))));
        r.step(vec![]);
        r.step(vec![egui::Event::Text(text.into())]);
        key(r, Key::Enter, Modifiers::NONE);
    };
    go(&mut r, &refs, "2:00");
    assert!(r.app.dialog.is_none());
    assert_eq!(row(&r, Kind::Video, 0), [(0, 0.0, 2.0), (1, 2.0, 4.0), (3, 4.0, 9.0)]);
    assert_eq!(row(&r, Kind::Audio, 0), [(0, 0.0, 2.0), (1, 2.0, 4.0)]);
    assert_eq!(r.app.selection.iter().map(|r| r.start).collect::<Vec<_>>(), [0, 2 * SEC]);
    assert_eq!(r.app.undo.len(), 1);
    r.app.undo();
    // Not a time: the window stays.
    go(&mut r, &refs, "two");
    assert!(r.app.dialog.take().is_some() && r.app.timeline == all);
    r.step(vec![]);
    r.step(vec![]);
    // Without moving the rest: a gap, or up to the next clip. A photo gets as long as asked, a file only so long.
    r.app.prefs.ripple_duration = false;
    go(&mut r, &refs[..1], "-1:00");
    assert_eq!(row(&r, Kind::Video, 0)[..2], [(0, 0.0, 4.0), (1, 5.0, 10.0)]);
    go(&mut r, &refs[..1], "9:00");
    assert_eq!(row(&r, Kind::Video, 0)[0], (0, 0.0, 5.0));
    r.app.prefs.ripple_duration = true;
    go(&mut r, &refs[1..], "1:00:00");
    assert_eq!(row(&r, Kind::Video, 0)[1..], [(1, 5.0, 15.0), (3, 15.0, 20.0)]);
    go(&mut r, &[ClipRef { start: 15 * SEC, ..refs[0] }], "1:00:00");
    assert_eq!(row(&r, Kind::Video, 0)[2], (3, 15.0, 75.0));
    // A lock keeps its track as it is.
    r.app.timeline.video[0].locked = true;
    let was = r.app.timeline.clone();
    r.app.selection = refs[..1].to_vec();
    r.app.change_duration("1:00");
    assert_eq!(r.app.timeline, was);
}

/// Speed points from the inspector and the ready-made ramps: same part of the file, clips after it follow, and
/// Paste Attributes takes them (and the volume keys, where they were) to another clip.
#[test]
fn speed_ramps_and_picked_attributes_work_from_the_interface() {
    let mut r = rig("ramps");
    put(&mut r, 0, 0, (1, 9), 0, 0);
    put(&mut r, 1, 8, (0, 6), 0, 0);
    let (v, a) = (ClipRef { kind: Kind::Video, track: 0, start: 0 }, ClipRef { kind: Kind::Audio, track: 0, start: 0 });
    r.app.selection = vec![v];
    r.app.show_inspector = true;
    r.app.undo.clear();
    let whole = r.app.timeline.clone();
    r.app.timeline_mon.playhead = 2 * SEC;
    r.app.add_speed_point(&[v]);
    r.app.timeline_mon.playhead = 6 * SEC;
    r.app.add_speed_point(&[v]);
    let clip = |r: &Rig, x: ClipRef| r.app.timeline.get(x).unwrap().clone();
    assert_eq!((clip(&r, v).rate.points.len(), clip(&r, v).len(), r.app.undo.len()), (2, 8 * SEC, 2), "points alone change nothing");
    r.app.add_speed_point(&[v]);
    assert_eq!(clip(&r, v).rate.points.len(), 2, "there's one already");
    (0..3).for_each(|_| r.step(vec![]));
    wheel(&mut r, Modifiers::NONE, egui::pos2(1500.0, 300.0), -5000.0);
    r.find("Change speed gently");
    r.app.undo();
    r.app.undo();
    assert_eq!(r.app.timeline, whole);

    r.app.timeline.get_mut(a).unwrap().volume_keys.set(5 * SEC, -6.0);
    r.app.speed_ramp(&[v], &[0.5, 2.0]);
    let near = |a: i64, b: i64| assert!((a - b).abs() < SEC / 25, "{a} {b}");
    let (c, s) = (clip(&r, v), clip(&r, a));
    near(c.file_range().0, SEC);
    near(c.file_range().1, 9 * SEC);
    near(c.len(), 8 * SEC * 4 / 5); // on average 1.25 times as fast
    assert_eq!((s.len(), r.app.timeline.video[0].clips[1].start), (c.len(), c.end()));
    near(s.rate.file(s.volume_keys.keys[0].t), 5 * SEC);
    assert!((c.rate.at(c.src_in) - 0.5).abs() < 0.01 && (c.rate.at(c.src_out) - 2.0).abs() < 0.01);
    (0..3).for_each(|_| r.step(vec![]));

    let ctx = r.ctx().clone();
    r.app.selection = vec![v];
    r.app.copy_clips(&ctx);
    let next = ClipRef { start: c.end(), ..v };
    r.app.selection = vec![next];
    let undo = r.app.undo.len();
    key(&mut r, Key::V, Modifiers::ALT);
    assert!(matches!(r.app.dialog, Some(super::Dialog::PasteAttributes)));
    r.step(vec![]);
    r.step(vec![]);
    let p = r.find_all("Speed").pop().unwrap(); // the window's, on top
    r.drag(p, p);
    key(&mut r, Key::Enter, Modifiers::NONE);
    assert!(r.app.dialog.is_none() && r.app.prefs.paste.speed);
    let (c, s) = (clip(&r, next), clip(&r, ClipRef { kind: Kind::Audio, ..next }));
    assert_eq!((c.rate.points.len(), r.app.undo.len()), (2, undo + 1));
    near(c.file_range().1, 6 * SEC);
    assert_eq!(s.volume_keys.keys[0].v, -6.0);
    near(s.rate.file(s.volume_keys.keys[0].t), 4 * SEC);
    // A plain speed takes the ramp away again.
    r.app.change_speed(&[v], 1.0);
    near(clip(&r, v).len(), 8 * SEC);
    assert!(clip(&r, v).rate.is_normal());
}

/// Speeds on several clips at once, on halves that were slipped, on ramps that are there already, and backwards.
#[test]
fn ramps_hold_together_on_awkward_clips() {
    let mut r = rig("awkward-ramps");
    let near = |a: i64, b: i64| assert!((a - b).abs() < SEC / 20, "{a} {b}");
    let get = |r: &Rig, x: ClipRef| r.app.timeline.get(x).unwrap().clone();
    let v = |track, start: i64| ClipRef { kind: Kind::Video, track, start: start * SEC };
    // The first clip's ramp moves the second, which is still waiting for its own.
    let clip = |media, start: i64, a: i64, b: i64, link| Clip { media, start: start * SEC, src_in: a * SEC, src_out: b * SEC, link, ..Clip::default() };
    r.app.timeline.video.resize_with(2, Default::default);
    r.app.timeline.audio.resize_with(2, Default::default);
    r.app.timeline.video[0].clips = vec![clip(0, 5, 0, 5, 0)];
    r.app.timeline.video[1].clips = vec![clip(1, 4, 0, 6, 7)];
    r.app.timeline.audio[1].clips = vec![clip(1, 10, 6, 9, 7)];
    r.app.timeline.solo.0 = true;
    r.app.selection = vec![v(0, 5), v(1, 4)];
    r.app.speed_ramp(&[v(0, 5), v(1, 4)], &[0.5, 2.0]);
    assert!((0..2).all(|t| r.app.timeline.video[t].clips[0].rate.points.len() == 2), "both have it");
    assert_eq!(r.app.selection.len(), 2);

    // Sound slipped by a second stays a second off.
    let mut r = rig("slipped-ramp");
    put(&mut r, 0, 0, (0, 8), 0, 0);
    let (pic, snd) = (v(0, 0), ClipRef { kind: Kind::Audio, ..v(0, 0) });
    let c = r.app.timeline.get_mut(snd).unwrap();
    (c.src_in, c.src_out) = (SEC, 9 * SEC);
    r.app.speed_ramp(&[pic], &[0.5, 2.0]);
    let (a, b) = (get(&r, pic), get(&r, snd));
    for t in [0, 1, 3, 5, 6] {
        near(b.look_at(t * SEC) - a.look_at(t * SEC), SEC);
    }
    // One more point in a gentle ramp: just as long.
    let len = a.len();
    r.app.timeline_mon.playhead = len / 4;
    r.app.add_speed_point(&[pic]);
    let a = get(&r, pic);
    assert_eq!(a.rate.points.len(), 3);
    near(a.len(), len);

    // Pasted from one backwards clip to a longer one: a point one second after the start stays there.
    let mut r = rig("backwards-ramp");
    put(&mut r, 0, 0, (0, 4), 0, 0);
    put(&mut r, 1, 20, (0, 10), 0, 0);
    r.app.change_speed(&[v(0, 0)], -1.0);
    r.app.timeline_mon.playhead = SEC;
    r.app.add_speed_point(&[v(0, 0)]);
    r.app.selection = vec![v(0, 0)];
    let ctx = r.ctx().clone();
    r.app.copy_clips(&ctx);
    r.app.selection = vec![v(0, 20)];
    r.app.paste_speed();
    let c = get(&r, v(0, 20));
    assert!(c.rate.speed < 0.0);
    near(c.rate.file_points()[0].0, 9 * SEC);
}

/// Clips over each other get their new length together: what follows moves once, by the longest.
#[test]
fn durations_of_stacked_clips_leave_no_gap() {
    let mut r = rig("stacked-duration");
    put(&mut r, 0, 0, (0, 10), 0, 0);
    put(&mut r, 1, 10, (0, 10), 0, 0);
    let clip = Clip { media: 3, src_out: 3 * SEC, ..Clip::default() };
    r.app.timeline.video.resize_with(2, Default::default);
    r.app.timeline.video[1].clips = vec![clip];
    r.app.prefs.ripple_duration = true;
    r.app.selection = vec![ClipRef { kind: Kind::Video, track: 0, start: 0 }, ClipRef { kind: Kind::Video, track: 0, start: 10 * SEC }, ClipRef { kind: Kind::Video, track: 1, start: 0 }];
    r.app.change_duration("5:00");
    assert_eq!(row(&r, Kind::Video, 0), [(0, 0.0, 5.0), (1, 5.0, 10.0)]);
    assert_eq!(row(&r, Kind::Audio, 0), [(0, 0.0, 5.0), (1, 5.0, 10.0)]);
    assert_eq!(row(&r, Kind::Video, 1), [(3, 0.0, 5.0)]);
}

/// Pressing and letting go changes nothing, with snapping on and something close by to snap to.
#[test]
fn a_click_changes_nothing() {
    let mut r = rig("click");
    (r.app.pps, r.app.scroll, r.app.prefs.snapping) = (60.0, 0.0, true);
    put(&mut r, 0, 1, (2, 6), 0, 0);
    put(&mut r, 1, 7, (2, 5), 0, 0);
    let r0 = vid(0, 1);
    r.app.selection = vec![vid(0, 7)];
    r.app.add_transition(&[Kind::Video]);
    let audio = r.app.audio.clone();
    r.app.timeline_mon.seek(&audio, SEC + SEC / 10); // 6 pixels past the first clip's start
    r.app.selection.clear();
    r.app.undo.clear();
    r.step(vec![]);
    let (tl, y) = (r.app.timeline.clone(), r.find("V1").y);
    assert!(tl.video[0].clips[1].trans_in.is_some(), "{:?} {:?}", r.app.status, row(&r, Kind::Video, 0));
    // The body, both edges, the top corners, and the transition's two ends.
    for (s, dx, dy) in [(3.0, 0.0, 0.0), (1.0, 3.0, 5.0), (5.0, -3.0, 5.0), (1.0, 5.0, -14.0), (5.0, -5.0, -14.0), (7.0, 1.0, 12.0), (8.0, -2.0, 12.0)] {
        let p = egui::pos2(x(s) + dx, y + dy);
        r.drag(p, p);
        assert!(r.app.timeline == tl && r.app.undo.is_empty(), "a click at {s} s, {dx} {dy}");
    }
    // Dragged a little it does snap to the playhead.
    let p = egui::pos2(x(3.0), y);
    r.drag(p, p + egui::vec2(4.0, 0.0));
    assert_eq!(r.app.timeline.video[0].clips[0].start, r.app.fps().snap(SEC + SEC / 10));
    r.app.undo();

    // Ctrl+click takes both linked halves out again, on whichever it is.
    for on in ["V1", "A1"] {
        r.app.selection.clear();
        let p = egui::pos2(x(3.0), y);
        r.drag(p, p);
        assert_eq!(r.app.selection.len(), 2);
        let q = egui::pos2(x(3.0), r.find(on).y);
        drag_held(&mut r, Modifiers::COMMAND, q, q);
        assert!(r.app.selection.is_empty(), "{on}: {:?}", r.app.selection);
        drag_held(&mut r, Modifiers::COMMAND, q, q);
        assert!(r.app.selection.contains(&r0) && r.app.selection.len() == 2);
    }
}

/// Clips over each other get another speed: what follows moves once, on every track.
#[test]
fn speeds_of_clips_over_each_other_move_the_rest_once() {
    let mut r = rig("speeds");
    r.app.prefs.ripple_speed = true;
    r.app.timeline.video.push(Default::default());
    r.app.timeline.video.push(Default::default());
    for (track, at) in [(0, 0), (1, 0), (0, 4), (1, 4), (2, 4)] {
        assert!(r.app.place_media(3, 0, 4 * SEC, at * SEC, false, Some(track), None));
    }
    let starts = |r: &Rig| (0..3).flat_map(|t| row(r, Kind::Video, t)).map(|c| (c.1, c.2)).collect::<Vec<_>>();
    // Photos have no speed: these play like files.
    r.app.media[3].info.still = false;
    for (speed, want) in [(0.5, [(0.0, 8.0), (8.0, 12.0), (0.0, 8.0), (8.0, 12.0), (8.0, 12.0)]), (2.0, [(0.0, 2.0), (2.0, 6.0), (0.0, 2.0), (2.0, 6.0), (2.0, 6.0)])] {
        r.app.change_speed(&[vid(0, 0), vid(1, 0)], speed);
        assert_eq!(starts(&r), want, "{speed}");
        r.app.undo();
    }
    // One after the other on a track under a long one: that decides, and the two still meet.
    r.app.timeline.video[1].clips.clear();
    assert!(r.app.place_media(3, 0, 8 * SEC, 0, false, Some(1), None) && r.app.place_media(3, 0, SEC, 8 * SEC, false, Some(0), None));
    r.app.change_speed(&[vid(0, 0), vid(0, 4), vid(1, 0)], 0.5);
    assert_eq!(starts(&r), [(0.0, 8.0), (8.0, 16.0), (16.0, 17.0), (0.0, 16.0), (8.0, 12.0)]);
    r.app.undo();
    // Linked neighbours on one track don't push each other twice.
    r.app.selection = vec![vid(0, 0), vid(0, 4)];
    r.app.link_selected(true);
    r.app.change_speed(&[vid(0, 4)], 0.5);
    assert_eq!(row(&r, Kind::Video, 0).iter().map(|c| (c.1, c.2)).collect::<Vec<_>>(), [(0.0, 8.0), (8.0, 16.0), (16.0, 17.0)]);
}

/// The playhead stops between frames while playing; edits go on frames, or right at the edge it's on.
#[test]
fn edits_at_the_playhead_are_on_frames() {
    let mut r = rig("on-frames");
    put(&mut r, 0, 0, (0, 10), 0, 0);
    r.app.media[1].info.duration = 5 * SEC + 1234; // ends within a frame
    r.app.source = Some(r.app.media[1].path.clone());
    r.app.timeline_mon.playhead = 2 * SEC + SEC / 90;
    r.app.set_mark(false);
    assert_eq!(r.app.timeline.mark_in, Some(2 * SEC));
    r.app.put_marks((None, None));
    r.app.source_edit(super::SourceEdit::Overwrite);
    let end = 7 * SEC + 1234;
    assert_eq!(r.app.timeline.video[0].clips[1].start, 2 * SEC);
    assert_eq!((r.app.timeline.video[0].clips[1].end(), r.app.timeline_mon.playhead), (end, end));
    // The next one follows without cutting into it.
    r.app.source_edit(super::SourceEdit::Overwrite);
    assert_eq!((r.app.timeline.video[0].clips[1].end(), r.app.timeline.video[0].clips[2].start), (end, end));
}

/// A whole timeline isn't gone at one click, and captions on their way to it don't land on another.
#[test]
fn deleting_a_timeline_asks_first() {
    let mut r = rig("delete-timeline");
    put(&mut r, 0, 0, (0, 4), 0, 0);
    r.app.duplicate_timeline(0);
    r.app.ask_delete_timeline(1);
    assert!(r.app.timelines.len() == 2 && matches!(r.app.dialog, Some(super::Dialog::DeleteTimeline(1))));
    r.step(vec![]);
    r.click_text("Delete");
    r.step(vec![]);
    assert!(r.app.timelines.len() == 1 && r.app.dialog.is_none());
}

/// Two cards' files of the same name don't end up as one.
#[test]
fn relinking_tells_files_of_the_same_name_apart() {
    let dir = std::env::temp_dir().join("rustcut-test").join("cards");
    let _ = std::fs::remove_dir_all(&dir);
    for card in ["CardA", "CardB"] {
        std::fs::create_dir_all(dir.join(card)).unwrap();
        std::fs::write(dir.join(card).join("C0001.MP4"), card).unwrap();
    }
    let wanted: Vec<std::path::PathBuf> = ["X:/old/CardA/C0001.MP4", "X:/old/CardB/C0001.MP4"].map(Into::into).to_vec();
    let mut found = super::media::find_files(&dir, &wanted, true);
    found.sort();
    assert_eq!(found, [(wanted[0].clone(), dir.join("CardA").join("C0001.MP4")), (wanted[1].clone(), dir.join("CardB").join("C0001.MP4"))]);
    // Only one is there: it goes to the one it was, also when the other is then looked for alone.
    assert_eq!(super::media::find_files(&dir.join("CardA"), &wanted, false), [(wanted[0].clone(), dir.join("CardA").join("C0001.MP4"))]);
    let mut r = rig("cards");
    (r.app.media[0].path, r.app.media[0].offline, r.app.media[1].path) = (dir.join("CardA").join("C0001.MP4"), false, wanted[1].clone());
    r.app.apply_relink(super::media::find_files(&dir.join("CardA"), &wanted[1..], true));
    assert_eq!(r.app.media[1].path, wanted[1]);
}

/// A file dropped on the timeline that's read while a clip is being dragged waits for the end of that.
#[test]
fn an_import_waits_for_a_drag() {
    let mut r = rig("import-drag");
    put(&mut r, 0, 0, (0, 4), 0, 0);
    let info = r.app.media[0].info.clone();
    r.app.probes.insert("late".into(), super::Probe::Ok { info, thumb: None, px: None });
    r.app.imports.push_back(("late".into(), 0, super::Then::Append));
    r.app.drag = Some(super::edit::Drag::Slip { r: vid(0, 0), grab: 0, slide: false, before: r.app.timeline.clone() });
    r.app.drain_imports();
    assert!(r.app.imports.len() == 1 && r.app.timeline.video[0].clips.len() == 1);
    r.app.drag = None;
    r.app.drain_imports();
    assert!(r.app.imports.is_empty() && r.app.timeline.video[0].clips.len() == 2);
}

/// Colours and compositions of clips on a locked track stay as they are.
#[test]
fn locked_clips_keep_their_look() {
    let mut r = rig("locked-look");
    put(&mut r, 0, 0, (0, 4), 0, 0);
    r.app.timeline.video[0].locked = true;
    r.app.set_grade(vid(0, 0), crate::grade::Grade { saturation: 0.2, ..Default::default() });
    r.app.set_comp(vid(0, 0), crate::comp::Comp::default());
    let c = &r.app.timeline.video[0].clips[0];
    assert!(c.grade.is_none() && c.comp.is_none() && r.app.look_before.is_none());
}

/// Dragging the speed of two clips, step by step: both keep up.
#[test]
fn a_speed_slider_reaches_every_clip_at_each_step() {
    let mut r = rig("speed-steps");
    r.app.prefs.ripple_speed = true;
    put(&mut r, 0, 0, (0, 4), 0, 0);
    put(&mut r, 0, 4, (4, 8), 0, 0);
    let base = r.app.timeline.clone();
    for (speed, end) in [(0.5, 16.0), (0.25, 32.0), (2.0, 4.0)] {
        r.app.timeline = r.app.with_speed(base.clone(), &[vid(0, 0), vid(0, 4)], |_| speed);
        assert_eq!(row(&r, Kind::Video, 0), [(0, 0.0, end / 2.0), (0, end / 2.0, end)]);
    }
}

/// AI Upscale: for every selected clip, one undo step, only offered below 4K, and it reaches the player's program.
#[test]
fn ai_upscale_is_a_switch_on_the_clip() {
    let mut r = rig("upscale");
    r.app.media[1].info.width = 3840;
    r.app.media[1].info.height = 2160;
    put(&mut r, 0, 0, (0, 4), 0, 0);
    put(&mut r, 0, 4, (0, 4), 0, 0);
    put(&mut r, 1, 8, (0, 4), 0, 0);
    let on = |r: &Rig| r.app.timeline.video[0].clips.iter().map(|c| c.upscale).collect::<Vec<_>>();
    r.app.show_inspector = true;
    r.app.selection = vec![vid(0, 0), vid(0, 4)];
    assert!(r.app.output_program().video[0].stack.is_none());
    r.step(vec![]);
    scroll_to(&mut r, "AI Upscale");
    r.click_text("AI Upscale");
    assert_eq!(on(&r), [true, true, false]);
    let p = r.app.output_program();
    let ups: Vec<_> = p.video.iter().map(|s| s.stack.as_ref().is_some_and(|s| s.layers[0].seg.upscale)).collect();
    assert_eq!(ups, [true, true, false]);
    r.app.undo();
    assert_eq!(on(&r), [false; 3]);
    r.app.selection = vec![vid(0, 8)];
    r.step(vec![]);
    scroll_to(&mut r, "Dynamic Zoom");
    assert!(r.find_all("AI Upscale").is_empty(), "it's 4K already");
    // On for one half of a cut clip only.
    r.app.timeline.split_all(2 * SEC);
    r.app.timeline.get_mut(vid(0, 2)).unwrap().upscale = true;
    let ups: Vec<_> = r.app.output_program().video.iter().take(2).map(|s| s.stack.as_ref().is_some_and(|s| s.layers[0].seg.upscale)).collect();
    assert_eq!(ups, [false, true]);
}

/// Smooth Cut goes on a cut like any transition, and its mode is picked in the inspector.
#[test]
fn smooth_cut_has_two_modes() {
    let mut r = rig("smooth-cut");
    put(&mut r, 0, 0, (0, 4), 0, 0);
    put(&mut r, 0, 4, (5, 9), 0, 0);
    r.app.selection.clear();
    r.app.timeline_mon.playhead = 4 * SEC;
    r.app.prefs.std_video = "Smooth Cut".into();
    r.app.add_transition(&[Kind::Video]);
    let fx = |r: &Rig| r.app.timeline.video[0].clips[1].trans_in.clone().unwrap().fx;
    assert_eq!((fx(&r).name.as_str(), fx(&r).p(0)), ("Smooth Cut", 1.0));
    r.step(vec![]);
    r.click_text("Faster");
    assert_eq!(fx(&r).p(0), 0.0);
    r.app.undo();
    assert_eq!(fx(&r).p(0), 1.0);
}

/// A transition's ease is picked in its inspector and stays when another transition takes its place.
#[test]
fn transitions_ease() {
    use crate::fx::Ease;
    let mut r = rig("ease");
    put(&mut r, 0, 0, (0, 4), 0, 0);
    put(&mut r, 0, 4, (5, 9), 0, 0);
    r.app.selection.clear();
    r.app.timeline_mon.playhead = 4 * SEC;
    r.app.add_transition(&[Kind::Video]);
    let fx = |r: &Rig| r.app.timeline.video[0].clips[1].trans_in.clone().unwrap().fx;
    r.step(vec![]);
    r.click_text("In & Out");
    assert_eq!(fx(&r).ease, Ease::InOut);
    r.app.selection.clear();
    r.app.prefs.std_video = "Push".into();
    r.app.add_transition(&[Kind::Video]);
    assert_eq!((fx(&r).name.as_str(), fx(&r).ease), ("Push", Ease::InOut));
    let text = serde_json::to_string(&fx(&r)).unwrap();
    assert_eq!(serde_json::from_str::<crate::fx::Fx>(&text).unwrap(), fx(&r));
}

/// Data burn-in: over clips and gaps, with the running timecode, in renders too, but not in stills, measured colours or
/// other timelines.
#[test]
fn data_is_burnt_in() {
    let mut r = rig("burn");
    put(&mut r, 0, 0, (0, 2), 0, 0);
    put(&mut r, 1, 4, (0, 2), 0, 0);
    let plain = r.app.output_program();
    r.app.timeline.burn = crate::timeline::Burn { timecode: true, clip: true, text: "Draft 2".into() };
    let words = |s: &crate::player::Seg| {
        let l = s.stack.as_ref().unwrap().layers.last().unwrap().clone();
        let text = l.seg.comp.unwrap().nodes.iter().find_map(|n| if let crate::comp::Op::Text(t) = &n.op { Some(t.text.clone()) } else { None });
        (l.seg.src_in / SEC, text.unwrap())
    };
    let p = r.app.output_program();
    assert_eq!(p, r.app.timeline_program());
    assert_eq!(p.video.iter().map(words).collect::<Vec<_>>(), [(0, "{timecode}   one   Draft 2".into()), (2, "{timecode}   Draft 2".into()), (4, "{timecode}   two   Draft 2".into())]);
    assert_eq!(p.duration(), plain.duration());
    assert!(r.app.clean_program() == plain && !r.app.timeline.burn.is_off());

    // In the gap, where no file is needed: bright letters near the bottom that change from frame to frame.
    let fps = r.app.fps();
    let at = |frame: i64| crate::player::still(&p, fps.time_of(frame), (640, 360), fps).unwrap().rgba;
    let (a, b) = (at(70), at(71));
    let bright = |f: &[u8]| f.chunks_exact(4).filter(|p| p[0] > 200).count();
    assert!(bright(&a) > 100 && bright(&a[..640 * 4 * 300]) == 0 && a != b, "{}", bright(&a));
    // To look at: %TEMP%\rustcut-test\burn.png
    let out = std::env::temp_dir().join("rustcut-test").join("burn.png");
    std::thread::spawn(move || crate::mf::init_thread().and_then(|_| crate::decode::save_picture(&out, 640, 360, &a))).join().unwrap().unwrap();

    // Switched on in the settings as an undo step.
    r.app.timeline.burn = Default::default();
    r.app.undo.clear();
    r.app.open_settings(super::settings::Page::Project);
    r.step(vec![]);
    r.find("Data Burn-In");
}

/// The bars over frames used twice are only drawn when asked for, and drawing them takes nothing from the timeline.
#[test]
fn duplicate_frames_are_marked() {
    let mut r = rig("repeats");
    put(&mut r, 0, 0, (0, 4), 0, 0);
    put(&mut r, 0, 4, (2, 6), 0, 0);
    let was = r.app.timeline.clone();
    r.app.prefs.repeats = true;
    r.step(vec![]);
    assert_eq!(r.app.timeline, was);
    let mut found: Vec<_> = was.repeats(SEC / 30, |_| true).into_iter().map(|(r, a, b)| (r, a / SEC, b / SEC)).collect();
    found.sort_by_key(|f| f.1);
    assert_eq!(found, [(vid(0, 0), 2, 4), (vid(0, 4), 4, 6)]);
}

/// Printer lights move the selected node's offset, each by one, as undo steps.
#[test]
fn printer_lights_move_the_offset() {
    let mut r = rig("lights");
    put(&mut r, 0, 0, (0, 4), 0, 0);
    (r.app.page, r.app.timeline_mon.playhead) = (Page::Color, SEC);
    r.step(vec![]);
    let offset = |r: &Rig| r.app.grade_of(vid(0, 0)).offset.map(|v| (v * 100.0).round() as i32);
    key(&mut r, Key::R, Modifiers::ALT);
    key(&mut r, Key::R, Modifiers::ALT);
    key(&mut r, Key::B, Modifiers::ALT | Modifiers::SHIFT);
    key(&mut r, Key::Equals, Modifiers::ALT);
    assert_eq!(offset(&r), [2, 0, -1, 1], "{}", r.app.status);
    r.step(vec![]);
    r.app.undo();
    assert_eq!(offset(&r), [2, 0, -1, 0]);
    (0..60).for_each(|_| key(&mut r, Key::G, Modifiers::ALT));
    assert_eq!(offset(&r)[1], 25, "as far as the wheel goes");
    // One typed in past the rim stays while another moves, and comes back a point at a time.
    r.app.set_grade(vid(0, 0), crate::grade::Grade { offset: [0.5, 0.0, 0.0, 0.0], ..Default::default() });
    r.step(vec![]);
    key(&mut r, Key::G, Modifiers::ALT);
    assert_eq!(offset(&r), [50, 1, 0, 0]);
    key(&mut r, Key::R, Modifiers::ALT | Modifiers::SHIFT);
    assert_eq!(offset(&r), [49, 1, 0, 0]);
}

/// The cursor says what a press would take: transitions' ends, fades, edges, markers, the playhead.
#[test]
fn cursors_show_what_can_be_dragged() {
    use egui::CursorIcon::{Default as Plain, Grab, ResizeColumn, ResizeHorizontal};
    let mut r = rig("cursors");
    (r.app.pps, r.app.scroll, r.app.prefs.snapping) = (60.0, 0.0, false);
    put(&mut r, 0, 0, (0, 5), 0, 0);
    put(&mut r, 1, 5, (2, 7), 0, 0);
    r.app.timeline_mon.playhead = 5 * SEC;
    r.app.add_transition(&[Kind::Video]);
    r.app.timeline.video[0].clips[0].fade_in = SEC;
    r.app.timeline.add_marker(8 * SEC);
    r.app.selection.clear();
    r.step(vec![]);
    let c = r.app.timeline.video[0].cuts(|t| t)[0].end;
    let (top, end) = (r.find("V1").y, c as f32 / SEC as f32);
    let p = |s: f32, y: f32| egui::pos2(x(s), top + y);
    assert_eq!(r.cursor(p(end, 60.0)), ResizeHorizontal, "a transition's end");
    assert_eq!(r.cursor(p(5.1, 60.0)), Plain, "its middle is only picked");
    assert_eq!(r.cursor(p(5.0, 20.0)), ResizeColumn, "the cut above it");
    assert_eq!(r.cursor(p(1.0, -5.0)), ResizeHorizontal, "a fade's end");
    assert_eq!(r.cursor(p(3.0, 20.0)), Plain);
    // Pressed but not moved yet, it stays.
    let at = p(1.0, -5.0);
    let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    r.cursor(at);
    r.step(vec![button(true)]);
    assert_eq!(r.cursor(at), ResizeHorizontal);
    r.step(vec![button(false)]);
    let corner = r.find_all(&r.app.fps().timecode(5 * SEC)).into_iter().filter(|p| p.x < x(0.0)).max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
    let ruler = |s: f32, px: f32| egui::pos2(x(s) + px, corner.y - 13.0);
    assert_eq!((r.cursor(ruler(8.0, 0.0)), r.cursor(ruler(5.0, 0.0)), r.cursor(ruler(6.5, 0.0))), (Grab, ResizeHorizontal, Plain));

    // Over a marker the playhead is what's taken, without a jump; the marker's own sides still move it.
    let marks = |r: &Rig| r.app.timeline.markers.iter().map(|m| m.t / SEC).collect::<Vec<_>>();
    r.app.timeline_mon.playhead = 8 * SEC;
    r.drag(ruler(8.0, 4.0), ruler(8.0, 4.0));
    assert_eq!(r.app.timeline_mon.playhead, 8 * SEC);
    r.drag(ruler(8.0, 4.0), ruler(6.0, 4.0));
    assert_eq!((r.app.timeline_mon.playhead, marks(&r)), (6 * SEC, vec![8]));
    r.app.timeline_mon.playhead = 8 * SEC;
    r.drag(ruler(8.0, 8.0), ruler(9.0, 8.0));
    assert_eq!(marks(&r), [9]);
}

/// Alt+drag copies to other tracks, and past the outermost one to a new track. Nothing that was there is covered by the other half.
#[test]
fn copies_go_to_other_and_new_tracks() {
    let mut r = rig("copy-tracks");
    (r.app.pps, r.app.scroll, r.app.prefs.snapping) = (60.0, 0.0, false);
    put(&mut r, 0, 0, (0, 3), 0, 0);
    r.step(vec![]);
    let whole = |r: &mut Rig| r.app.selection = vec![ClipRef { kind: Kind::Video, track: 0, start: 0 }];
    let (v1, a1) = (egui::pos2(x(1.5), r.find("V1").y + 20.0), egui::pos2(x(1.5), r.find("A1").y + 10.0));
    let one = vec![(0, 0.0, 3.0)];
    let late = vec![(0, 1.0, 4.0)];

    // Far above V1 and a second later: V2 is new, and so is A2, as A1 is taken there.
    whole(&mut r);
    let undo = r.app.undo.len();
    let (nv, na) = (r.app.timeline.video.len(), r.app.timeline.audio.len());
    drag_held(&mut r, Modifiers::ALT, v1, v1 + egui::vec2(60.0, -150.0));
    let last = r.app.timeline.video.len() - 1;
    assert_eq!((row(&r, Kind::Video, 0), row(&r, Kind::Video, last), row(&r, Kind::Audio, 0), row(&r, Kind::Audio, 1)), (one.clone(), late.clone(), one.clone(), late.clone()));
    assert_eq!(r.app.undo.len(), undo + 1);
    let link = |r: &Rig, k: Kind, t: usize| r.app.timeline.tracks(k)[t].clips[0].link;
    assert!(link(&r, Kind::Video, last) == link(&r, Kind::Audio, 1) && link(&r, Kind::Video, last) != link(&r, Kind::Video, 0));
    r.app.undo();
    assert_eq!((r.app.timeline.video.len(), r.app.timeline.audio.len()), (nv, na));

    // Only the sound, below every track, at the same time.
    r.app.selection.clear();
    r.app.timeline.solo.0 = false;
    r.step(vec![]);
    drag_held(&mut r, Modifiers::ALT | Modifiers::SHIFT, a1, a1 + egui::vec2(0.0, 200.0));
    let last = r.app.timeline.audio.len() - 1;
    assert!(last > 0 && row(&r, Kind::Audio, last) == one && row(&r, Kind::Audio, 0) == one && row(&r, Kind::Video, 0) == one);
    r.app.undo();

    // A new track goes under the subtitles; without Alt a drag up there makes none.
    r.app.timeline.solo.0 = false;
    r.app.timeline.video.truncate(1);
    r.app.timeline.video.push(crate::timeline::Track { subtitle: Some(Default::default()), ..Default::default() });
    whole(&mut r);
    r.step(vec![]);
    let v1 = egui::pos2(x(1.5), r.find("V1").y + 20.0);
    r.drag(v1, v1 + egui::vec2(60.0, -250.0));
    assert_eq!(r.app.timeline.video.len(), 2);
    r.app.undo();
    whole(&mut r);
    drag_held(&mut r, Modifiers::ALT, v1, v1 + egui::vec2(60.0, -250.0));
    assert_eq!((r.app.timeline.video.len(), row(&r, Kind::Video, 1), r.app.timeline.is_subtitles(Kind::Video, 2)), (3, late, true));
}

/// A composition goes from clip to clip and leaves the inspector's settings; a Mini Composition starts out empty.
#[test]
fn compositions_are_copied_and_made_from_nothing() {
    use crate::comp::{ClipFx, Comp, Op};
    let mut r = rig("comp-copy");
    put(&mut r, 0, 0, (0, 3), 0, 0);
    put(&mut r, 1, 3, (2, 5), 0, 0);
    let at = |start: i64| ClipRef { kind: Kind::Video, track: 0, start: start * SEC };
    let mut c = Comp::new();
    let blur = c.add_effect(Op::Blur { size: [10.0; 2], lock: true });
    c.node_mut(blur).unwrap().anim.entry("Size".into()).or_default().set(SEC, 40.0);
    r.app.timeline.get_mut(at(0)).unwrap().comp = Some(c.into());
    let mut c = Comp::new();
    let own = c.inspector();
    c.node_mut(own).unwrap().op = Op::Inspector(ClipFx { opacity: 0.5, ..Default::default() });
    r.app.timeline.get_mut(at(3)).unwrap().comp = Some(c.into());
    r.step(vec![]);
    let ctx = r.ctx().clone();
    r.app.selection = vec![at(3)];
    r.app.run_action("copy_comp", &ctx);
    assert!(r.app.comp_board.is_none(), "that one is only the inspector's");
    r.app.selection = vec![at(0)];
    menu(&mut r, "Edit", "Copy Composition");
    r.app.selection = vec![at(3)];
    let undo = r.app.undo.len();
    menu(&mut r, "Edit", "Paste Composition");
    let c = r.app.comp_of(at(3));
    let size = c.nodes.iter().find(|n| matches!(n.op, Op::Blur { .. })).unwrap().anim["Size"].keys[0].t;
    assert!(size == 3 * SEC && c.nodes.iter().any(|n| matches!(&n.op, Op::Inspector(f) if f.opacity == 0.5)), "a second into the clip, which begins at 2 s of its file");
    assert_eq!(r.app.undo.len(), undo + 1);
    r.app.timeline.video[0].locked = true;
    let was = r.app.timeline.clone();
    r.app.paste_comp(&[at(0)]);
    assert!(r.app.timeline == was, "not on a locked track");
    r.app.timeline.video[0].locked = false;

    r.app.selection.clear();
    r.app.timeline_mon.playhead = SEC;
    let i = super::effects::library().iter().position(|i| i.name == "Mini Composition").unwrap();
    r.app.apply_effect(i);
    let new = r.app.selection[0];
    let mut c = r.app.comp_of(new);
    assert!(new.track > 0 && !r.app.timeline.get(new).unwrap().adjust && c.nodes.len() == 1);
    assert!(c.render(crate::comp::Img::new(16, 9), SEC, None).px.iter().all(|p| p[3] == 0.0), "clear: what's below shows");
    let back = Op::catalog().into_iter().find(|(_, op)| op.label() == "Background").unwrap().1;
    super::compose::add_node(&mut c, back, None, [0.0; 2]);
    assert!(c.render(crate::comp::Img::new(16, 9), SEC, None).px.iter().all(|p| p[3] == 1.0), "its first node shows at once");
}

/// A new speed changes the pitch; the inspector's switch says otherwise for the clip and its sound, in one undo step. Another
/// speed and Paste Attributes keep that choice, and clips from before there was one keep their pitch.
#[test]
fn the_pitch_switch_works_from_the_inspector() {
    let mut r = rig("pitch");
    put(&mut r, 0, 0, (1, 9), 0, 0);
    put(&mut r, 1, 20, (0, 6), 0, 0);
    let (v, other) = (ClipRef { kind: Kind::Video, track: 0, start: 0 }, ClipRef { kind: Kind::Video, track: 0, start: 20 * SEC });
    (r.app.selection, r.app.show_inspector, r.app.prefs.ripple_speed) = (vec![v], true, false);
    let kept = |r: &Rig, v: ClipRef| r.app.timeline.linked(v).into_iter().map(|x| r.app.timeline.get(x).unwrap().rate.keep_pitch).collect::<Vec<_>>();
    r.app.change_speed(&[v], 2.0);
    assert_eq!(kept(&r, v), [false; 2]);
    (0..3).for_each(|_| r.step(vec![]));
    wheel(&mut r, Modifiers::NONE, egui::pos2(1500.0, 300.0), -5000.0);
    let undo = r.app.undo.len();
    r.click_text("Change Pitch");
    assert_eq!((kept(&r, v), r.app.undo.len()), (vec![true; 2], undo + 1));
    r.app.change_speed(&[v], 1.5);
    assert_eq!(kept(&r, v), [true; 2]);
    let ctx = r.ctx().clone();
    r.app.copy_clips(&ctx);
    r.app.selection = vec![other];
    r.app.paste_speed();
    assert_eq!((kept(&r, other), r.app.timeline.get(other).unwrap().rate.speed), (vec![true; 2], 1.5));
    let old = |s: &str| serde_json::from_str::<crate::timeline::Rate>(s).unwrap().keep_pitch;
    assert!(old(r#"{"speed":2.0,"from":0}"#) && !old(r#"{"speed":2.0,"from":0,"keep_pitch":false}"#));
}
