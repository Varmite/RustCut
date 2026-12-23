//! Settings ▸ AI: the switch, and how to connect each AI app. Most of them keep their local servers in a small file,
//! where Connect puts RustCut.

use std::path::{Path, PathBuf};

use eframe::egui::{self, Color32, RichText};
use serde_json::{Value, json};

use super::App;
use super::settings::{row, section};
use super::widgets::round_button;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    /// A JSON file with a list of `mcpServers`.
    Json,
    /// Codex's config.toml.
    Toml,
    /// A command to run.
    Command,
    /// Any other app: only what to fill in.
    Other,
}

struct Link {
    name: &'static str,
    kind: Kind,
    /// The app's settings file, and a folder that's there when the app is.
    place: fn() -> Option<(PathBuf, PathBuf)>,
    /// What to do after connecting.
    then: &'static [&'static str],
}

fn home(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from)
}

const LINKS: [Link; 7] = [
    Link {
        name: "Claude",
        kind: Kind::Json,
        place: || {
            // Installed from the Store or Claude's newer installer, Windows gives it an AppData of its own.
            let own = std::fs::read_dir(home("LOCALAPPDATA")?.join("Packages")).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("Claude_"));
            let dir = own.map(|e| e.path().join(r"LocalCache\Roaming\Claude")).find(|d| d.is_dir()).or(home("APPDATA").map(|d| d.join("Claude")))?;
            Some((dir.join("claude_desktop_config.json"), dir))
        },
        then: &["Quit Claude completely: right-click its icon beside the clock, then Quit. Closing the window isn't enough. Open it again.", "Ask it something about your project. The first time, Claude asks whether it may use RustCut.", "If it doesn't know RustCut: quit Claude first, press Connect again, then open it."],
    },
    Link { name: "Claude Code", kind: Kind::Command, place: || None, then: &["Start claude. Typing /mcp shows rustcut in the list."] },
    Link {
        name: "ChatGPT, Codex",
        kind: Kind::Toml,
        place: || {
            let dir = home("CODEX_HOME").or(home("USERPROFILE").map(|d| d.join(".codex")))?;
            Some((dir.join("config.toml"), dir))
        },
        then: &["Restart the ChatGPT desktop app, or start codex again: they share these settings. ChatGPT in the browser can't reach programs on your PC.", "Ask it something about your project."],
    },
    Link {
        name: "Gemini CLI",
        kind: Kind::Json,
        place: || home("USERPROFILE").map(|d| (d.join(r".gemini\settings.json"), d.join(".gemini"))),
        then: &["Start gemini again, in a folder it trusts. Typing /mcp shows rustcut in the list."],
    },
    Link {
        name: "Cursor",
        kind: Kind::Json,
        place: || home("USERPROFILE").map(|d| (d.join(r".cursor\mcp.json"), d.join(".cursor"))),
        then: &["Restart Cursor. If rustcut is switched off in its list of MCP servers, switch it on.", "Ask its agent something about your project."],
    },
    Link {
        name: "VS Code",
        kind: Kind::Json,
        place: || {
            let dir = home("COPILOT_HOME").or(home("USERPROFILE").map(|d| d.join(".copilot")))?;
            Some((dir.join("mcp-config.json"), home("APPDATA")?.join("Code")))
        },
        then: &["Restart VS Code and open its Copilot chat.", "Ask it something about your project."],
    },
    Link { name: "Other", kind: Kind::Other, place: || None, then: &[] },
];

/// This program, as AI apps should start it.
fn program() -> String {
    std::env::current_exe().map_or("rustcut.exe".into(), |p| p.display().to_string())
}

fn entry(exe: &str) -> Value {
    json!({ "type": "stdio", "command": exe, "args": ["--mcp"], "tools": ["*"] })
}

/// `entry` with only what this app's file knows.
fn entry_for(name: &str, exe: &str) -> Value {
    let mut e = entry(exe);
    if name != "VS Code"
        && let Some(m) = e.as_object_mut()
    {
        m.remove("tools");
        if name != "Cursor" {
            m.remove("type");
        }
    }
    e
}

fn toml_entry(exe: &str) -> String {
    // A JSON text is written like a TOML one.
    format!("[mcp_servers.rustcut]\ncommand = {}\nargs = [\"--mcp\"]\n", json!(exe))
}

/// The file's text with RustCut in it, or why that can't be done.
fn with_us(link: &Link, old: &str, exe: &str) -> Result<String, String> {
    let old = old.trim_start_matches('\u{feff}');
    if link.kind == Kind::Json {
        let odd = "that file has something in it RustCut doesn't understand, so it was left alone. Add it by hand, below";
        let mut v: Value = if old.trim().is_empty() { json!({}) } else { serde_json::from_str(old).map_err(|_| odd)? };
        let all = v.as_object_mut().ok_or(odd)?.entry("mcpServers").or_insert_with(|| json!({}));
        all.as_object_mut().ok_or(odd)?.insert("rustcut".into(), entry_for(link.name, exe));
        return serde_json::to_string_pretty(&v).map_err(|e| e.to_string());
    }
    // Another way to write the same table; a second one would break the file.
    if old.lines().any(|l| l.trim_start().starts_with("mcp_servers")) {
        return Err("the servers in that file are written in a way RustCut doesn't change. Add it by hand, below".into());
    }
    let (mut out, mut ours) = (String::new(), false);
    for l in old.lines() {
        if l.trim_start().starts_with('[') {
            let name: String = l.chars().filter(|c| !c.is_whitespace() && *c != '"').collect();
            ours = name.starts_with("[mcp_servers.rustcut]") || name.starts_with("[mcp_servers.rustcut.");
        }
        if !ours {
            out += l;
            out += "\n";
        }
    }
    let gap = if out.trim().is_empty() { "" } else { "\n" };
    Ok(format!("{}{gap}{}", if gap.is_empty() { "" } else { &out }, toml_entry(exe)))
}

fn connected(link: &Link, exe: &str) -> bool {
    let Some(text) = (link.place)().and_then(|p| std::fs::read_to_string(p.0).ok()) else { return false };
    match link.kind {
        Kind::Json => serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).is_ok_and(|v| v["mcpServers"]["rustcut"]["command"] == exe),
        _ => text.contains("[mcp_servers.rustcut]") && text.contains(&json!(exe).to_string()),
    }
}

/// Put RustCut in an app's settings file. What was there stays, and is kept beside it as it was.
fn connect(link: &Link, file: &Path, exe: &str) -> Result<(), String> {
    let old = match std::fs::read(file) {
        Ok(b) => String::from_utf8(b).map_err(|_| "that file isn't plain text")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.to_string()),
    };
    let new = with_us(link, &old, exe)?;
    let write = || {
        std::fs::create_dir_all(file.parent().unwrap_or(Path::new("")))?;
        if !old.is_empty() {
            let mut kept = file.as_os_str().to_owned();
            kept.push(".before-rustcut");
            std::fs::write(kept, &old)?;
        }
        crate::project::write_atomic(file, new.as_bytes())
    };
    write().map_err(|e: std::io::Error| e.to_string())
}

/// The connect page's state, forgotten when another page opens.
#[derive(Default)]
pub struct Connect {
    link: usize,
    /// Which apps are connected, once looked up.
    on: Option<Vec<bool>>,
    trouble: String,
}

fn code(ui: &mut egui::Ui, text: &str) {
    ui.horizontal_top(|ui| {
        let w = ui.available_width() - 70.0;
        let words = egui::Label::new(RichText::new(text).monospace().size(11.5).color(Color32::from_gray(210))).wrap();
        ui.allocate_ui(egui::vec2(w, 0.0), |ui| ui.add(words));
        if round_button(ui, "Copy", false).clicked() {
            ui.ctx().copy_text(text.into());
        }
    });
}

fn step(ui: &mut egui::Ui, n: &mut usize, text: &str) {
    *n += 1;
    ui.add_space(6.0);
    ui.add(egui::Label::new(RichText::new(format!("{n}.  {text}")).color(Color32::from_gray(205))).wrap());
}

impl App {
    pub(super) fn connect_ui(&mut self, ui: &mut egui::Ui) {
        section(ui, "AI Control");
        let mut on = self.prefs.ai;
        row(ui, "Let AI apps control RustCut", "While this is on, AI apps you've connected can see the open project and edit it. Each change is one step of undo", |ui| ui.checkbox(&mut on, ""));
        self.prefs.ai = on;
        let trouble = self.ai_server.as_ref().and_then(|s| s.trouble.lock().unwrap().clone());
        ui.label(match (&trouble, on) {
            (Some(t), _) => RichText::new(t).color(Color32::from_rgb(230, 110, 90)),
            (None, true) => RichText::new("On. Keep RustCut open while the AI works.").color(Color32::from_rgb(120, 190, 120)),
            (None, false) => RichText::new("Off: nothing can reach RustCut.").weak(),
        });
        ui.add_space(2.0);
        ui.add(egui::Label::new(RichText::new("What the AI looks at (names, the timeline, single frames) goes to the company behind it. Your files stay here.").weak()).wrap());

        section(ui, "Connect Your AI App");
        let exe = program();
        let mut c = std::mem::take(&mut self.connect);
        ui.horizontal_wrapped(|ui| {
            for (i, l) in LINKS.iter().enumerate() {
                if ui.add(egui::Button::selectable(c.link == i, RichText::new(l.name).size(13.0)).min_size(egui::vec2(0.0, 26.0))).clicked() {
                    (c.link, c.trouble) = (i, String::new());
                }
            }
        });
        let link = &LINKS[c.link];
        let ready = c.on.get_or_insert_with(|| LINKS.iter().map(|l| connected(l, &exe)).collect())[c.link];
        let place = (link.place)();
        let mut n = 0;
        ui.add_space(4.0);
        match link.kind {
            Kind::Json | Kind::Toml => {
                step(ui, &mut n, "Press this:");
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_space(18.0);
                    if round_button(ui, &if ready { "Connect Again".into() } else { format!("Connect {}", link.name) }, !ready).clicked()
                        && let Some((file, _)) = &place
                    {
                        c.trouble = connect(link, file, &exe).err().map_or(String::new(), |e| format!("Didn't work: {e}"));
                        c.on = None;
                        self.prefs.ai |= c.trouble.is_empty();
                    }
                    if ready {
                        ui.colored_label(Color32::from_rgb(120, 190, 120), "Connected");
                    } else if place.as_ref().is_some_and(|p| !p.1.is_dir()) {
                        ui.weak(format!("{} doesn't seem to be on this PC yet", link.name));
                    }
                });
                if !c.trouble.is_empty() {
                    ui.add(egui::Label::new(RichText::new(&c.trouble).color(Color32::from_rgb(230, 110, 90))).wrap());
                }
            }
            Kind::Command => {
                step(ui, &mut n, "Turn on the switch above.");
                step(ui, &mut n, "Copy this, and run it in PowerShell:");
                code(ui, &format!("claude mcp add --transport stdio --scope user rustcut -- \"{exe}\" --mcp"));
            }
            Kind::Other => {
                step(ui, &mut n, "Turn on the switch above.");
                step(ui, &mut n, "Any app that can start a local (stdio) MCP server works. Add one to it with this command:");
                code(ui, &exe);
                step(ui, &mut n, "And this argument:");
                code(ui, "--mcp");
                step(ui, &mut n, "Or, where it wants JSON:");
                code(ui, &by_hand(link, &exe));
            }
        }
        for t in link.then {
            step(ui, &mut n, t);
        }
        if let Some((file, _)) = place {
            ui.add_space(8.0);
            egui::CollapsingHeader::new("Or by hand").id_salt(link.name).show(ui, |ui| {
                ui.add(egui::Label::new(format!("Turn on the switch above, and add this to {}", file.display())).wrap());
                code(ui, &by_hand(link, &exe));
            });
        }
        self.connect = c;

        section(ui, "Things to Ask");
        for t in ["What's on my RustCut timeline?", "Remove the silences from the first clip and add a title that says Holiday.", "Look at a frame of every clip and make their colours match.", "Render it for the web."] {
            ui.label(RichText::new(format!("“{t}”")).color(Color32::from_gray(190)));
        }
    }
}

fn by_hand(link: &Link, exe: &str) -> String {
    match link.kind {
        Kind::Toml => toml_entry(exe),
        _ => serde_json::to_string_pretty(&json!({ "mcpServers": { "rustcut": entry_for(link.name, exe) } })).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Program Files\Rust'Cut\rustcut.exe";

    #[test]
    fn an_apps_other_settings_stay() {
        let link = |name: &str| LINKS.iter().find(|l| l.name == name).unwrap();
        let old = r#"{ "theme": "dark", "mcpServers": { "files": { "command": "npx" }, "rustcut": { "command": "old" } } }"#;
        let new = with_us(link("Claude"), &format!("\u{feff}{old}"), EXE).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&new).unwrap(), json!({ "theme": "dark", "mcpServers": { "files": { "command": "npx" }, "rustcut": { "command": EXE, "args": ["--mcp"] } } }));
        assert!(with_us(link("VS Code"), "", EXE).unwrap().contains("\"stdio\""));
        for bad in ["// a comment\n{}", "[1]", r#"{ "mcpServers": 3 }"#] {
            assert!(with_us(link("Cursor"), bad, EXE).is_err());
        }

        let codex = link("ChatGPT, Codex");
        let old = "model = \"x\"\n\n[mcp_servers.rustcut]\ncommand = \"old\"\n[mcp_servers.rustcut.env]\nA = \"1\"\n\n[mcp_servers.other]\ncommand = \"npx\"\n";
        let new = with_us(codex, old, EXE).unwrap();
        assert_eq!(new, format!("model = \"x\"\n\n[mcp_servers.other]\ncommand = \"npx\"\n\n{}", toml_entry(EXE)));
        assert_eq!(with_us(codex, &new, EXE).unwrap().matches("rustcut]").count(), 1);
        assert!(toml_entry(EXE).contains(r#""C:\\Program Files\\Rust'Cut\\rustcut.exe""#));
        assert!(with_us(codex, "mcp_servers = { a = { command = \"b\" } }", EXE).is_err());
    }

    #[test]
    fn connecting_keeps_the_old_file() {
        let dir = std::env::temp_dir().join("rustcut-test").join("connect");
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("sub").join("mcp.json");
        connect(&LINKS[0], &file, EXE).unwrap();
        let first = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, r#"{"a":1}"#).unwrap();
        connect(&LINKS[0], &file, EXE).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("sub").join("mcp.json.before-rustcut")).unwrap(), r#"{"a":1}"#);
        assert!(std::fs::read_to_string(&file).unwrap().contains("\"a\": 1") && first.contains("rustcut.exe"));
        std::fs::write(&file, "{ not json").unwrap();
        assert!(connect(&LINKS[0], &file, EXE).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ not json", "left alone");
    }
}
