<p align="center"><img src="assets/icon.svg" width="112" alt=""></p>
<h1 align="center">RustCut</h1>
<p align="center">A video editor for Windows, written from scratch in Rust.</p>

> RustCut is young. Something went wrong? Please [report it](https://github.com/Varmite/RustCut/issues): what you clicked
> just before helps most. Copies of projects that matter are always a good idea.

![The Edit page](docs/edit.png)

## Download

Get the installer from the [releases page](https://github.com/Varmite/RustCut/releases) and run it. It installs for you
only, so it needs no administrator. Uninstalling leaves your projects where they are.

- It's made for 64-bit Windows 11 and a graphics card that decodes and encodes video. So far it has only been tried on
  one PC, with an NVIDIA RTX 4060; Windows 10 and other cards are untested.
- The installer isn't signed, so Windows may show a warning the first time: *More info ▸ Run anyway*.
- At the first start RustCut installs [FFmpeg](https://ffmpeg.org) by itself (105 MB), unless it's on your PC already. It's
  what opens ProRes, DNxHR, Ogg, EXR and more, and renders H.265, AV1, ProRes, DNxHR and MKV.
- New versions are offered inside the program: one click downloads and installs them.

## What it does

- **Media**: bins, smart bins that fill themselves by rules, thumbnails, skimming, relinking, several timelines in a project, live save with backups.
- **Edit**: tracks for picture, sound and subtitles; trimming, rolling, slipping and sliding, also from the keyboard; compound clips; an index of every clip and marker; speed changes and speed ramps with smooth
  slow motion; dynamic zoom; cutting at scene changes and removing silence; about 190 transitions, titles, generators and
  effects, among them Smooth Cut, which hides jump cuts by morphing one shot into the next.
- **Captions**: English speech is written down on your own PC, for the selected clips or the whole timeline, and becomes captions in
  the style you like: karaoke, highlighted words, one word at a time, and everything about them can be changed.
- **Compose**: a node graph for each clip, with masks, keying, tracking, motion blur, keyframed slow motion with optical flow (Time Stretcher), trails and keyframes.
- **AI Upscale and slow motion**: small or old clips come out up to 4 times bigger and sharper when you render, and slow motion can have its missing frames drawn by a model. Both run on your own graphics card.
- **Smart Mask**: draw over a person or thing and it's cut out and followed, on the Color and Compose pages. Two models to
  choose from: a fast one, and one that finds hair and soft edges up to 4K.
- **Color**: automatic balance, matching one shot to another, wheels, log wheels, midtone detail, curves, qualifiers, tracked windows, LUTs, scopes, effects on any node, an alpha output to cut backgrounds out, and serial, parallel and layer nodes.
- **Sound**: a mixer, equalizers, sound effects, noise removal and loudness; music that ducks under speech, markers on
  the beats of a song, and clips lined up by their sound.
- **Deliver**: a render queue with H.264, H.265, AV1, ProRes, DNxHR and image sequences, up to 8K at 120 fps. It's still there when you open RustCut again.
- **AI control**: Claude, ChatGPT, Gemini and other AI apps can edit for you in the open window ([how](#connect-an-ai-app)).

![The Color page](docs/color.png)

Your footage stays on your PC. The program goes online for these things only: asking GitHub for a new version at the start
(Settings ▸ General turns it off), getting FFmpeg at the first start (from GitHub), and what you ask it to download: an
update, the Smart Mask, transcription, upscaling and slow motion models (from Hugging Face) or NVIDIA's Audio Effects (from NVIDIA).

## Connect an AI app

RustCut has an [MCP](https://modelcontextprotocol.io) server built in. An AI app you connect can look at the timeline and its
frames, add and trim clips, titles, effects and subtitles, colour, mix and render. Every change is one step of undo.

1. In RustCut, open **Settings ▸ AI** and pick your app.
2. Press **Connect**. This also turns on *Let AI apps control RustCut*, which is off until you want it.
3. Restart the AI app, keep RustCut open, and ask: *“What's on my RustCut timeline?”*

| App | How it connects |
|---|---|
| Claude (desktop) | Connect, then quit Claude from its icon beside the clock and open it again |
| ChatGPT (desktop), Codex | Connect once for both, then restart. ChatGPT in the browser can't reach programs on your PC |
| Gemini CLI, Cursor, VS Code (Copilot) | Connect, then restart it |
| Claude Code | Turn the switch on, then run the command Settings ▸ AI shows |
| Anything else that starts local (stdio) MCP servers | Command: the full path of `rustcut.exe`; argument: `--mcp` |

By hand, it's this in the app's MCP settings file, with your own path:

```json
{
  "mcpServers": {
    "rustcut": {
      "command": "C:\\Users\\you\\AppData\\Local\\Programs\\RustCut\\rustcut.exe",
      "args": ["--mcp"]
    }
  }
}
```

What the AI looks at (names, the timeline, single frames) goes to the company behind it. Only programs you run on this PC
can reach RustCut, and only while the switch is on.

## Build it yourself

With [Rust](https://rustup.rs) and Microsoft's C++ build tools:

```sh
cargo build --release   # target/release/rustcut.exe
cargo test
tools/release.ps1        # the program and its installer (needs Inno Setup 6 and Python)
```

The media tests need a graphics card and Windows Media Foundation, and a lot of memory when they run all together.

## Credits

Noise removal uses [DeepFilterNet3](https://github.com/Rikorose/DeepFilterNet) by Hendrik Schröter (MIT). Smart Mask downloads
[SAM 2.1](https://github.com/facebookresearch/sam2) by Meta and [ViTMatte](https://github.com/hustvl/ViTMatte) by HUST (both
Apache 2.0) when asked; transcription downloads [Whisper](https://github.com/openai/whisper) by OpenAI in the format of
[whisper.cpp](https://github.com/ggml-org/whisper.cpp) (both MIT). AI Upscale downloads [Real-ESRGAN](https://github.com/xinntao/Real-ESRGAN)
[as AMD publishes it](https://huggingface.co/amd/ryzenai-realesrgan) (Apache 2.0), and AI slow motion
[RIFE](https://github.com/hzwer/Practical-RIFE) 4.25 lite by hzwer (MIT). The interface is
built with [egui](https://github.com/emilk/egui). Every licence is installed next to the program.

RustCut is an independent project. It is not connected to or endorsed by the Rust project, or by Blackmagic Design, the
makers of DaVinci Resolve, and contains none of their code or artwork.

## License

[MIT](LICENSE)
