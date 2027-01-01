//! Lets AI apps work RustCut through MCP (modelcontextprotocol.io). An AI app starts `rustcut.exe --mcp` and talks to it
//! over standard input and output; that small helper (`bridge`) hands each message to the open window through a named
//! pipe (`Server`), which answers it. The pipe only exists while Settings ▸ AI has it on.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, HANDLE};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE};
use windows::core::HSTRING;

/// The version without a handshake: every request says which one it speaks.
const NEW: &str = "2026-07-28";
/// Those that begin with `initialize`, newest first.
const OLD: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const CLOSED: &str = "RustCut can't be reached. Ask the person to open RustCut and turn on Settings > AI > \"Let AI apps control RustCut\", then try again.";

/// How an app gets something done in the window: the tool, what it was given, and where the answer goes.
pub struct Call {
    pub tool: String,
    pub args: Value,
    pub reply: Sender<Answer>,
    /// Nobody waits for it any more.
    pub gone: Arc<AtomicBool>,
}

pub enum Answer {
    Done(String),
    /// It couldn't be done, and why: the AI can put it right and try again.
    Wrong(String),
    /// A frame, still to be made: that takes a while, so the pipe's own thread does it.
    Frame { program: crate::player::Program, t: i64, size: (u32, u32), fps: crate::monitor::Fps },
    /// Not ready: ask again in a moment, with this tool and these arguments.
    Later(String, Value),
}

/// Only for this Windows user (others get a pipe of their own). `RUSTCUT_PIPE`: another name, for tests.
pub fn pipe_name() -> String {
    if cfg!(test) {
        return format!(r"\\.\pipe\RustCut-test-app-{}", std::process::id());
    }
    let who = std::env::var("RUSTCUT_PIPE").unwrap_or_else(|_| {
        let (mut buf, mut n) = ([0u16; 257], 257);
        // Not the USERNAME variable: AI apps don't pass all of them on.
        let ok = unsafe { windows::Win32::System::WindowsProgramming::GetUserNameW(Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut n) }.is_ok();
        if ok { String::from_utf16_lossy(&buf[..(n as usize).saturating_sub(1)]) } else { "user".into() }
    });
    format!(r"\\.\pipe\RustCut-{who}")
}

// ---- the helper an AI app starts ------------------------------------------------------------------

/// `rustcut.exe --mcp`: pass messages on until the AI app closes its end.
pub fn bridge() {
    let name = pipe_name();
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        // Notifications get no answer, and none matters to the window.
        if serde_json::from_str::<Value>(&line).is_ok_and(|v| v.is_object() && v.get("id").is_none()) {
            continue;
        }
        // While the window can't be reached, the tools can still be listed; using one says what to do.
        let answer = ask(&name, &line).ok().or_else(|| handle(&line, &|_, _| Answer::Wrong(CLOSED.into())));
        if let Some(a) = answer
            && (writeln!(out, "{}", a.trim_end()).is_err() || out.flush().is_err())
        {
            break;
        }
    }
}

/// One message to the window at `name`, and its answer.
pub fn ask(name: &str, line: &str) -> std::io::Result<String> {
    const BUSY: i32 = 231; // it's answering another AI app
    let start = Instant::now();
    let mut f = loop {
        // The other end may see who we are, but not act as us.
        match OpenOptions::new().read(true).write(true).security_qos_flags(0x1_0000).open(name) {
            Err(e) if e.raw_os_error() == Some(BUSY) && start.elapsed() < Duration::from_secs(60) => std::thread::sleep(Duration::from_millis(20)),
            r => break r?,
        }
    };
    f.write_all(line.trim_end().as_bytes())?;
    f.write_all(b"\n")?;
    let mut back = String::new();
    BufReader::new(f).read_line(&mut back)?;
    if back.is_empty() { Err(std::io::ErrorKind::UnexpectedEof.into()) } else { Ok(back) }
}

// ---- the window's end -----------------------------------------------------------------------------

/// Answers AI apps while it exists.
pub struct Server {
    name: String,
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    /// Why it can't be reached, if it can't.
    pub trouble: Arc<Mutex<Option<String>>>,
}

impl Server {
    /// `send` hands a call to the window.
    pub fn new(name: String, send: impl Fn(Call) + Send + 'static) -> Self {
        let s = Self { name: name.clone(), stop: Default::default(), ended: Default::default(), trouble: Default::default() };
        let (stop, ended, trouble) = (s.stop.clone(), s.ended.clone(), s.trouble.clone());
        std::thread::spawn(move || {
            serve(&name, &stop, &trouble, &|tool, args| call(&send, &stop, tool, args));
            ended.store(true, Ordering::Relaxed);
        });
        s
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let (name, ended) = (self.name.clone(), self.ended.clone());
        // It may be waiting for someone to connect: do that until it has noticed.
        std::thread::spawn(move || {
            while !ended.load(Ordering::Relaxed) {
                let _ = OpenOptions::new().read(true).write(true).open(&name);
                std::thread::sleep(Duration::from_millis(50));
            }
        });
    }
}

/// shortcut: one message at a time; AI apps wait for each other, give each its own thread if that's ever felt.
fn serve(name: &str, stop: &AtomicBool, trouble: &Mutex<Option<String>>, call: &dyn Fn(&str, &Value) -> Answer) {
    // Being the first instance means nobody else can pose as RustCut. Another window of it may have the name: wait.
    let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_REJECT_REMOTE_CLIENTS;
    let pipe = loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let h = unsafe { CreateNamedPipeW(&HSTRING::from(name), PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE, mode, 1, 1 << 16, 1 << 16, 0, None) };
        if !h.is_invalid() {
            break h;
        }
        *trouble.lock().unwrap() = Some("Another RustCut window is the one AI apps reach now".into());
        std::thread::sleep(Duration::from_millis(500));
    };
    *trouble.lock().unwrap() = None;
    let mut file = unsafe { File::from_raw_handle(pipe.0) }; // closes it at the end
    while !stop.load(Ordering::Relaxed) {
        if unsafe { ConnectNamedPipe(HANDLE(pipe.0), None) }.is_err_and(|e| e.code() != ERROR_PIPE_CONNECTED.to_hresult()) {
            std::thread::sleep(Duration::from_millis(50));
        } else if !stop.load(Ordering::Relaxed) {
            let mut line = String::new();
            // 16 MB is far more than any message needs.
            let read = BufReader::new((&file).take(1 << 24)).read_line(&mut line);
            if read.is_ok_and(|n| n > 0)
                && let Some(answer) = handle(&line, call)
            {
                let _ = file.write_all(answer.as_bytes()).and_then(|_| file.write_all(b"\n"));
                let _ = unsafe { FlushFileBuffers(HANDLE(pipe.0)) }; // or what's unread is lost by the next line
            }
        }
        let _ = unsafe { DisconnectNamedPipe(HANDLE(pipe.0)) };
    }
}

/// Have the window do it, and wait for the answer.
fn call(send: &dyn Fn(Call), stop: &AtomicBool, tool: &str, args: &Value) -> Answer {
    let (mut tool, mut args, start) = (tool.to_string(), args.clone(), Instant::now());
    loop {
        let (reply, answer) = channel();
        let gone = Arc::new(AtomicBool::new(false));
        send(Call { tool: tool.clone(), args: args.clone(), reply, gone: gone.clone() });
        let got = loop {
            match answer.recv_timeout(Duration::from_millis(200)) {
                Ok(a) => break a,
                Err(RecvTimeoutError::Timeout) if !stop.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(45) => {}
                Err(_) => {
                    gone.store(true, Ordering::Relaxed);
                    return Answer::Wrong("RustCut is busy: the person may be dragging something or have a file window open. Nothing was changed; try again in a moment.".into());
                }
            }
        };
        match got {
            // This one only waits for the waveforms: nothing happens unless it's asked again.
            Answer::Later(t, _) if t == "auto_edit" && start.elapsed() > Duration::from_secs(45) => {
                return Answer::Wrong("RustCut is still reading the sound of these clips. Nothing was changed yet; call this again in a minute.".into());
            }
            Answer::Later(..) if start.elapsed() > Duration::from_secs(45) => return Answer::Done("Still working on it. Look at get_project in a while to see how it went.".into()),
            Answer::Later(t, a) => {
                (tool, args) = (t, a);
                std::thread::sleep(Duration::from_millis(100));
            }
            a => return a,
        }
    }
}

// ---- the protocol ---------------------------------------------------------------------------------

/// The answer to one message, on one line. None: it needs none.
pub fn handle(line: &str, call: &dyn Fn(&str, &Value) -> Answer) -> Option<String> {
    let error = |id: &Value, code: i32, message: &str, data: Option<Value>| {
        let mut e = json!({ "code": code, "message": message });
        if let Some(d) = data {
            e["data"] = d;
        }
        Some(json!({ "jsonrpc": "2.0", "id": id, "error": e }).to_string())
    };
    let Ok(v) = serde_json::from_str::<Value>(line) else { return error(&Value::Null, -32700, "Parse error", None) };
    let Some(method) = v["method"].as_str() else { return error(&v["id"], -32600, "Invalid request", None) };
    let id = v.get("id")?;
    let params = &v["params"];
    let meta = &params["_meta"];
    let version = meta["io.modelcontextprotocol/protocolVersion"].as_str();
    if version.is_some_and(|v| v != NEW) {
        return error(id, -32022, "Unsupported protocol version", Some(json!({ "supported": [NEW], "requested": version })));
    }
    if version.is_some() && !meta["io.modelcontextprotocol/clientCapabilities"].is_object() || version.is_none() && method == "server/discover" {
        return error(id, -32602, "Missing protocolVersion or clientCapabilities in _meta", None);
    }
    let server = json!({ "name": "rustcut", "title": "RustCut", "version": env!("CARGO_PKG_VERSION") });
    let mut result = match method {
        "server/discover" => json!({ "supportedVersions": [NEW], "capabilities": { "tools": {} }, "instructions": ABOUT, "ttlMs": 3_600_000, "cacheScope": "private" }),
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or("");
            let speak = OLD.into_iter().find(|v| *v == asked).unwrap_or(OLD[0]);
            json!({ "protocolVersion": speak, "capabilities": { "tools": {} }, "serverInfo": server, "instructions": ABOUT })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools(), "ttlMs": 3_600_000, "cacheScope": "private" }),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            if !tools().iter().any(|t| t["name"] == name) {
                return error(id, -32602, &format!("Unknown tool: {name}"), None);
            }
            let none = json!({});
            let args = params.get("arguments").filter(|a| !a.is_null()).unwrap_or(&none);
            let answer = match call(name, args) {
                Answer::Frame { program, t, size, fps } => jpeg(&program, t, size, fps).map(|b| json!({ "type": "image", "data": base64(&b), "mimeType": "image/jpeg" })),
                Answer::Done(s) => Ok(json!({ "type": "text", "text": s })),
                Answer::Wrong(e) => Err(e),
                Answer::Later(..) => Err("Not ready yet; try again in a moment.".into()),
            };
            let wrong = answer.is_err();
            json!({ "content": [answer.unwrap_or_else(|e| json!({ "type": "text", "text": e }))], "isError": wrong })
        }
        _ => return error(id, -32601, "Method not found", None),
    };
    if version.is_some() {
        result["resultType"] = "complete".into();
        result["_meta"] = json!({ "io.modelcontextprotocol/serverInfo": server });
    }
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string())
}

fn jpeg(p: &crate::player::Program, t: i64, size: (u32, u32), fps: crate::monitor::Fps) -> Result<Vec<u8>, String> {
    let f = crate::player::still(p, t, size, fps)?;
    let path = std::env::temp_dir().join(format!("rustcut-frame-{}-{:?}.jpg", std::process::id(), std::thread::current().id()));
    let bytes = crate::decode::save_picture(&path, f.width, f.height, &f.rgba).map_err(|e| e.message()).and_then(|_| std::fs::read(&path).map_err(|e| e.to_string()));
    let _ = std::fs::remove_file(&path);
    bytes
}

fn base64(b: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i > c.len() { '=' } else { ABC[(n >> (18 - 6 * i) & 63) as usize] as char });
        }
    }
    out
}

// ---- what can be done -----------------------------------------------------------------------------

const ABOUT: &str = "RustCut is a video editor that is open on this person's PC; they see every change as you make it. \
Start with get_project: it shows the media, the timeline and how clips are named. \
Times are seconds from the start of the timeline. A clip is named by its track and a time inside it, like V1@12.5 (V1 is the lowest video track, higher ones cover it; A1 is the first audio track). Names change when clips move: use the ones in the latest answer. \
A clip's picture and its sound are usually two linked clips (V1@0 and A1@0) that move, trim and split together. \
Look at your work with see_frame. Each call is one step of undo. \
Use list_library for the names of transitions, titles, generators and effects, and run_command for anything without a tool of its own.";

/// What each tool takes; `App::ai_do` (app/ai.rs) does them.
fn tools() -> &'static Vec<Value> {
    static ALL: std::sync::LazyLock<Vec<Value>> = std::sync::LazyLock::new(|| {
        let n = |d: &str| json!({ "type": "number", "description": d });
        let s = |d: &str| json!({ "type": "string", "description": d });
        let b = |d: &str| json!({ "type": "boolean", "description": d });
        let list = |of: &str, d: &str| json!({ "type": "array", "items": { "type": of }, "description": d });
        let any = |d: &str| json!({ "type": "object", "description": d });
        let one = |d: &str, of: &[&str]| json!({ "type": "string", "enum": of, "description": d });
        let clips = || list("string", "The clips, like [\"V1@0\", \"A1@12.5\"]");
        let clip = || s("The clip, like V1@12.5");
        // Read: changes nothing. Edit: can be undone. Out: leaves something behind that undo doesn't take back.
        let tool = |kind: &str, name: &str, title: &str, about: &str, props: Value, need: &[&str]| {
            json!({ "name": name, "title": title, "description": about,
                "inputSchema": { "type": "object", "properties": props, "required": need, "additionalProperties": false },
                "annotations": { "title": title, "readOnlyHint": kind == "read", "destructiveHint": false, "openWorldHint": false } })
        };
        vec![
            tool("read", "get_project", "See the project", "The open project: its media, timelines, tracks with their clips and settings, markers, playhead, what the person has selected, and renders. Without an open project: the list of projects.", json!({ "from": n("Only clips after this time"), "to": n("Only clips before this time") }), &[]),
            tool("read", "see_frame", "See a frame", "The picture of the timeline at a time, as a render would show it.", json!({ "at": n("Seconds; the playhead if left out"), "width": n("Pixels, 160 to 1920; 960 if left out") }), &[]),
            tool("read", "list_library", "List effects", "Names of transitions, titles, generators, effects and audio effects, for add_from_library. With a search that finds 12 or fewer, also their settings and ranges.", json!({ "section": one("", &["Video Transitions", "Audio Transitions", "Titles", "Generators", "Effects", "Audio Effects"]), "search": s("Part of a name or folder") }), &[]),
            tool("out", "open_project", "Open a project", "Save the open project and open another one, or make a new one.", json!({ "name": s("The project's name"), "create": b("Make a new project with this name") }), &["name"]),
            tool("out", "import_media", "Import media", "Add files from this PC to the media pool. Files or folders, as full paths like C:\\Videos\\a.mp4. An .srt file becomes a subtitle track.", json!({ "paths": list("string", "Full paths") }), &["paths"]),
            tool("edit", "set_timeline", "Timelines and format", "Open or make a timeline, or set the open one's picture size and frame rate.", json!({ "open": s("Open the timeline with this name"), "create": s("Make and open a new timeline with this name"), "width": n("Pixels"), "height": n("Pixels"), "fps": n("Frames a second, like 24 or 29.97"), "zoom_to_fit": b("Clips of another shape fill the picture, cut off at two sides, instead of having black bars") }), &[]),
            tool("edit", "add_clip", "Add a clip", "Put a media file on the timeline: picture and sound together, linked. It replaces what's in its place unless insert is true.", json!({ "media": s("Its name in the media pool, or its full path"), "at": n("Where it starts; the end of the timeline if left out"), "source_in": n("Start at this second of the file"), "source_out": n("Stop at this second of the file (photos: how long they last)"), "video_track": n("1 is V1; one more than there are makes a new track"), "audio_track": n("1 is A1; one more than there are makes a new track"), "only": one("Just the picture or just the sound", &["video", "audio"]), "insert": b("Push what's after it along instead of replacing it") }), &["media"]),
            tool("edit", "add_from_library", "Add an effect, title or transition", "Titles, generators, the Adjustment Clip and the (empty) Mini Composition become clips at `at`. Transitions go on an edge of `clip`; effects and audio effects on `clip`. Names come from list_library.", json!({ "name": s("The exact name"), "section": s("As list_library says it, for a name used in more than one"), "at": n("Titles and generators: where; the playhead if left out"), "duration": n("Titles, generators, transitions: how long"), "video_track": n("Titles and generators: 1 is V1; a free one above the clips if left out"), "clip": clip(), "edge": one("Transitions: which end of the clip; start if left out", &["start", "end"]), "text": list("string", "Titles: the words of each of its texts, in order; \\n starts a new line"), "text_style": any("Titles: as in set_clip"), "settings": any("Effects and transitions: values by name, as list_library shows them") }), &["name"]),
            tool("edit", "move_clips", "Move or copy clips", "Move clips (and the ones linked to them) as a group. They replace what's where they land.", json!({ "clips": clips(), "to": n("Where the earliest of them should start"), "tracks_up": n("Tracks up (or down, below 0)"), "copy": b("Leave them and put copies there") }), &["clips"]),
            tool("edit", "trim_clip", "Trim a clip", "Move a clip's start or end to another time on the timeline, as far as its file and neighbours allow.", json!({ "clip": clip(), "start": n("New start"), "end": n("New end"), "ripple": b("Move everything after it along, leaving no gap; `start` then says where the kept part begins now") }), &["clip"]),
            tool("edit", "split", "Split clips", "Cut clips in two at these times: the clips given, or those on every track.", json!({ "at": list("number", "Times"), "clips": clips() }), &["at"]),
            tool("edit", "delete", "Delete", "Delete clips (and the ones linked to them), or everything on the timeline between two times. The files stay.", json!({ "clips": clips(), "from": n("Start of the stretch"), "to": n("End of the stretch"), "close_gap": b("Move what follows into the gap; true if left out") }), &[]),
            tool("edit", "set_clip", "Change clips", "Change settings of clips. Only what's given changes. Picture settings go to the picture clip and sound settings to the sound clip of a linked pair by themselves.", json!({ "clips": clips(),
                "x": n("Middle of the picture, 0 (left) to 1 (right); 0.5 is centred"), "y": n("0 (top) to 1 (bottom)"), "size": n("1 is as the timeline fits it, 2 is twice as big"), "aspect": n("1 keeps its shape, 2 makes it twice as wide"), "rotation": n("Degrees, counter-clockwise"), "flip_h": b("Mirror"), "flip_v": b("Upside down"), "crop": list("number", "Left, right, top, bottom: how much to cut off, 0 to 1"), "opacity": n("0 to 1"), "blend": one("How it mixes with the tracks below", &["Normal", "Add", "Multiply", "Screen", "Darken", "Lighten", "Difference", "Overlay", "Soft Light", "Hard Light", "Color Dodge", "Color Burn", "Subtract"]),
                "volume": n("dB, -60 to 20; 0 is as recorded. Takes the place of volume keyframes"), "pan": n("-1 (left) to 1 (right)"), "remove_noise": n("Background noise removal, 0 (off) to 1"),
                "fade_in": n("Seconds"), "fade_out": n("Seconds"), "speed": n("1 is normal, 0.5 half, 2 double, -1 backwards (0.1 to 8)"), "enabled": b("false hides or mutes it"),
                "text": list("string", "Titles: the words of each of its texts, in order. Subtitles: the words"), "text_style": any("Titles: font (a Windows font), bold, italic, size (0.1 is a tenth of the picture's height), color and outline_color and box_color ([r,g,b,a], 0 to 1), outline, shadow, opacity, center ([x,y], 0 to 1), align (Left, Center, Right)") }), &["clips"]),
            tool("edit", "set_effect", "Change an effect", "Change, switch off or remove an effect that's on a clip (get_project lists them with their settings).", json!({ "clip": clip(), "effect": s("Its name"), "settings": any("Values by name"), "off": b("Switch it off or on"), "remove": b("Take it off") }), &["clip", "effect"]),
            tool("edit", "animate", "Animate with keyframes", "Make a value change over time. Replaces that value's keyframes; an empty list removes them.", json!({ "clip": clip(), "value": s("x, y, size, rotation, opacity or volume; or with `effect` the name of one of its settings"), "effect": s("An effect on the clip"), "keys": json!({ "type": "array", "items": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 }, "description": "[time on the timeline, value] pairs" }), "ease": one("Between keys; Smooth if left out", &["Smooth", "Linear", "Hold"]) }), &["clip", "value", "keys"]),
            tool("edit", "grade_clips", "Colour clips", "Colour grading. Only what's given changes. Look at see_frame before and after.", json!({ "clips": clips(), "reset": b("Start from no grade"), "contrast": n("0 to 2; 1 is unchanged"), "pivot": n("0 to 1"), "saturation": n("0 to 2; 1 is unchanged"), "hue": n("-180 to 180"), "temperature": n("-1 cool to 1 warm"), "tint": n("-1 green to 1 magenta"), "shadows": n("-1 to 1"), "highlights": n("-1 to 1"), "boost": n("Colour boost, -1 to 1"), "detail": n("Detail in the middle tones, -1 soft to 1 strong"),
                "lift": list("number", "Dark parts: red, green, blue, all; each -0.5 to 0.5, 0 is unchanged. Small steps like 0.03 show"), "gamma": list("number", "Middle parts, the same way"), "gain": list("number", "Bright parts, the same way"), "offset": list("number", "Everything, the same way"), "log_shadow": list("number", "Only the darkest third, the same way"), "log_mid": list("number", "Only the middle"), "log_high": list("number", "Only the brightest part"), "lut": s("A LUT imported in RustCut, by name; empty for none") }), &["clips"]),
            tool("edit", "add_marker", "Add a marker", "Mark a time on the timeline.", json!({ "at": n("Where"), "name": s(""), "note": s(""), "length": n("Seconds, for a stretch") }), &["at"]),
            tool("edit", "add_subtitles", "Add subtitles", "Put captions on a new subtitle track: give all of them in one call.", json!({ "captions": { "type": "array", "items": { "type": "object", "properties": { "start": { "type": "number" }, "end": { "type": "number" }, "text": { "type": "string" } }, "required": ["start", "end", "text"] } } }), &["captions"]),
            tool("edit", "auto_edit", "Edit by itself", "remove_silence cuts the silent parts out; scene_cuts splits clips where the picture changes to another scene; normalize sets the loudest peak to -1 dB, or the loudness to `lufs`.", json!({ "action": one("", &["remove_silence", "scene_cuts", "normalize"]), "clips": clips(), "lufs": n("normalize: like -14 for the web") }), &["action", "clips"]),
            tool("edit", "go_to", "Move the playhead", "Move the playhead, and play from there.", json!({ "at": n("Where"), "play": b("Start playing") }), &["at"]),
            tool("out", "render", "Render", "Render the timeline to a new file in the person's render folder; nothing is overwritten. It runs in the background: get_project shows how far it is.", json!({ "name": s("File name without ending; the timeline's name if left out"), "preset": one("Standard (H.264) if left out", &["Standard (H.264)", "Web Video 1080p", "Web Video 4K", "Small File", "Fast Draft", "Best Quality (H.265)", "Editing Master (ProRes)", "Sound Only (WAV)"]), "from": n("Only from here"), "to": n("Only to here") }), &[]),
            tool("edit", "run_command", "Run a command", "Run one of RustCut's commands, as its keyboard shortcut would, on the playhead and selection. Without a command: the list of them.", json!({ "command": s("The command's id"), "at": n("Move the playhead here first"), "select": clips() }), &[]),
            tool("edit", "undo", "Undo", "Take back the latest steps, or do them again.", json!({ "steps": n("How many; 1 if left out"), "redo": b("Do again instead") }), &[]),
        ]
    });
    &ALL
}

#[cfg(test)]
mod tests {
    use super::*;

    fn say(line: Value) -> Value {
        let call = |tool: &str, args: &Value| match tool {
            "undo" => Answer::Wrong("nothing".into()),
            _ => Answer::Done(format!("{tool} {args}\nsecond line")),
        };
        let a = handle(&line.to_string(), &call).unwrap();
        assert!(!a.contains('\n'), "one line each");
        serde_json::from_str(&a).unwrap()
    }

    #[test]
    fn apps_with_a_handshake_are_understood() {
        for v in OLD {
            let a = say(json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "protocolVersion": v, "capabilities": {}, "clientInfo": { "name": "x", "version": "1" } } }));
            assert_eq!((a["id"].clone(), a["result"]["protocolVersion"].clone(), a["result"]["serverInfo"]["name"].clone()), (json!(0), json!(v), json!("rustcut")));
        }
        let a = say(json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "protocolVersion": "2031-01-01" } }));
        assert_eq!(a["result"]["protocolVersion"], OLD[0]);
        assert_eq!(handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, &|_, _| panic!()), None);
        let a = say(json!({ "jsonrpc": "2.0", "id": "a", "method": "tools/call", "params": { "name": "get_project" } }));
        assert_eq!(a["result"], json!({ "content": [{ "type": "text", "text": "get_project {}\nsecond line" }], "isError": false }));
        let a = say(json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "undo", "arguments": {} } }));
        assert_eq!(a["result"]["isError"], true);
        assert_eq!(say(json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "format_disk" } }))["error"]["code"], -32602);
        assert_eq!(say(json!({ "jsonrpc": "2.0", "id": 5, "method": "resources/list" }))["error"]["code"], -32601);
        let bad: Value = serde_json::from_str(&handle("{oops", &|_, _| panic!()).unwrap()).unwrap();
        assert_eq!(bad["error"]["code"], -32700);
    }

    #[test]
    fn apps_without_a_handshake_are_understood() {
        let meta = |v: &str| json!({ "io.modelcontextprotocol/protocolVersion": v, "io.modelcontextprotocol/clientCapabilities": {} });
        let a = say(json!({ "jsonrpc": "2.0", "id": "d", "method": "server/discover", "params": { "_meta": meta(NEW) } }));
        let r = &a["result"];
        assert_eq!((r["supportedVersions"].clone(), r["resultType"].clone()), (json!([NEW]), json!("complete")));
        assert!(r["ttlMs"].is_number() && r["cacheScope"].is_string() && r["capabilities"]["tools"].is_object());
        assert!(say(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": meta(NEW) } }))["result"]["ttlMs"].is_number());
        let a = say(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": meta("1900-01-01") } }));
        assert_eq!((a["error"]["code"].clone(), a["error"]["data"].clone()), (json!(-32022), json!({ "supported": [NEW], "requested": "1900-01-01" })));
        assert_eq!(say(json!({ "jsonrpc": "2.0", "id": 1, "method": "server/discover" }))["error"]["code"], -32602);
    }

    #[test]
    fn every_tool_is_well_formed() {
        let mut names: Vec<&str> = tools().iter().map(|t| t["name"].as_str().unwrap()).collect();
        for t in tools() {
            let props = t["inputSchema"]["properties"].as_object().unwrap();
            for need in t["inputSchema"]["required"].as_array().unwrap() {
                assert!(props.contains_key(need.as_str().unwrap()), "{} needs {need}", t["name"]);
            }
            assert!(!t["description"].as_str().unwrap().is_empty());
        }
        names.sort();
        names.dedup();
        assert_eq!(names.len(), tools().len());
    }

    #[test]
    fn base64_matches_the_standard() {
        for (a, b) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64(a.as_bytes()), b);
        }
    }

    #[test]
    fn the_pipe_carries_messages_and_goes_away() {
        let name = format!(r"\\.\pipe\RustCut-test-{}", std::process::id());
        let line = |n: usize| json!({ "jsonrpc": "2.0", "id": n, "method": "tools/call", "params": { "name": "go_to", "arguments": { "at": n } } }).to_string();
        assert!(ask(&name, &line(0)).is_err(), "nobody's there yet");
        // The window: the first answer is "later".
        let window = |c: Call| {
            let first = c.tool == "go_to";
            let _ = c.reply.send(if first { Answer::Later("then".into(), c.args.clone()) } else { Answer::Done(format!("at {}", c.args["at"])) });
        };
        let server = Server::new(name.clone(), window);
        let start = Instant::now();
        while ask(&name, &line(0)).is_err() {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
        // Several apps at once.
        let all: Vec<_> = (1..6).map(|n| { let (name, l) = (name.clone(), line(n)); std::thread::spawn(move || ask(&name, &l).unwrap()) }).collect();
        for (n, t) in all.into_iter().enumerate() {
            let a: Value = serde_json::from_str(&t.join().unwrap()).unwrap();
            assert_eq!((a["id"].clone(), a["result"]["content"][0]["text"].clone()), (json!(n + 1), json!(format!("at {}", n + 1))));
        }
        // A second window waits for its turn.
        let second = Server::new(name.clone(), window);
        std::thread::sleep(Duration::from_millis(100));
        assert!(second.trouble.lock().unwrap().is_some());
        drop(second);
        let ended = server.ended.clone();
        drop(server);
        while !ended.load(Ordering::Relaxed) {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(100));
        assert!(ask(&name, &line(1)).is_err(), "switched off, nobody answers");
    }
}
