<p align="center"><img src="assets/icon.svg" width="112" alt=""></p>
<h1 align="center">RustCut</h1>
<p align="center">A video editor for Windows, written from scratch in Rust.</p>

> **This is a beta.** Expect bugs, and keep copies of projects that matter to you. Please
> [report what goes wrong](https://github.com/Varmite/RustCut/issues): what you clicked just before helps most.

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

- **Media**: bins, thumbnails, skimming, relinking, several timelines in a project, live save with backups.
- **Edit**: tracks for picture, sound and subtitles; trimming, rolling, slipping and sliding; speed changes with smooth
  slow motion; dynamic zoom; cutting at scene changes and removing silence; about 190 transitions, titles, generators and
  effects.
- **Compose**: a node graph for each clip, with masks, keying, tracking, motion blur and keyframes.
- **Color**: wheels, curves, qualifiers, tracked windows, LUTs, scopes, and serial, parallel and layer nodes.
- **Sound**: a mixer, equalizers, sound effects, noise removal and loudness.
- **Deliver**: a render queue with H.264, H.265, AV1, ProRes and DNxHR, up to 8K at 120 fps.

![The Color page](docs/color.png)

Your footage stays on your PC. The program goes online for these things only: asking GitHub for a new version at the start
(Settings ▸ General turns it off), getting FFmpeg at the first start (from GitHub), and what you ask it to download: an
update, the Smart Mask model (from Hugging Face) or NVIDIA's Audio Effects (from NVIDIA).

## Build it yourself

With [Rust](https://rustup.rs) and Microsoft's C++ build tools:

```sh
cargo build --release   # target/release/rustcut.exe
cargo test
tools/release.ps1        # the program and its installer (needs Inno Setup 6 and Python)
```

The media tests need a graphics card and Windows Media Foundation, and a lot of memory when they run all together.

## Credits

Noise removal uses [DeepFilterNet3](https://github.com/Rikorose/DeepFilterNet) by Hendrik Schröter (MIT). The interface is
built with [egui](https://github.com/emilk/egui). Every licence is installed next to the program.

RustCut is an independent project. It is not connected to or endorsed by the Rust project, or by Blackmagic Design, the
makers of DaVinci Resolve, and contains none of their code or artwork.

## License

[MIT](LICENSE)
