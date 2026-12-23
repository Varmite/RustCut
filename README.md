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
- [FFmpeg](https://ffmpeg.org) is optional. With it on your PC (`winget install Gyan.FFmpeg`) you can also open ProRes,
  DNxHR, Ogg, EXR and more, and render H.265, AV1, ProRes, DNxHR and MKV.

## What it does

- **Media**: bins, thumbnails, skimming, relinking, several timelines in a project, live save with backups.
- **Edit**: tracks for picture, sound and subtitles; trimming, rolling, slipping and sliding; speed changes; about 190
  transitions, titles, generators and effects.
- **Compose**: a node graph for each clip, with masks, keying, tracking, motion blur and keyframes.
- **Color**: wheels, curves, qualifiers, tracked windows, LUTs, scopes, and serial, parallel and layer nodes.
- **Sound**: a mixer, equalizers, sound effects, noise removal and loudness.
- **Deliver**: a render queue with H.264, H.265, AV1, ProRes and DNxHR, up to 8K at 120 fps.

![The Color page](docs/color.png)

Your footage stays on your PC. The program only goes online when you press a button that downloads something: the Smart
Mask model (from Hugging Face) or NVIDIA's Audio Effects (from NVIDIA).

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
