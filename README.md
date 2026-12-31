# LavaXEmu — A LavaX virtual machine written in Rust

<p align="center">
  <img src="res/logo-banner.png" alt="LavaXEmu" width="600">
</p>

<p align="center">
  <a href="https://aloyshf.github.io/LavaXEmu/"><img src="https://img.shields.io/badge/Website-LavaXEmu-00D4FF?logo=githubpages&logoColor=white" alt="Website"></a>
  <a href="https://github.com/AloysHF/LavaXEmu/actions/workflows/ci.yml"><img src="https://github.com/AloysHF/LavaXEmu/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://git.libretro.com/libretro/lavaxemu/-/pipelines"><img src="https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fgit.libretro.com%2Fapi%2Fv4%2Fprojects%2Flibretro%252Flavaxemu%2Fpipelines%3Fref%3Dmaster%26per_page%3D1&query=%24%5B0%5D.status&label=Pipeline%20Status&logo=gitlab&cacheSeconds=300" alt="Gitlab Pipeline Status" ></a>
  <a href="https://github.com/AloysHF/LavaXEmu/releases/latest"><img src="https://img.shields.io/github/v/release/AloysHF/LavaXEmu" alt="Release"></a>
  <a href="https://github.com/AloysHF/LavaXEmu/releases"><img src="https://img.shields.io/github/downloads/AloysHF/LavaXEmu/total" alt="Downloads"></a>
  <a href="https://sonarcloud.io/dashboard?id=AloysHF_LavaXEmu"><img src="https://sonarcloud.io/api/project_badges/measure?project=AloysHF_LavaXEmu&metric=alert_status" alt="Quality Gate Status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPL%202.0-blue.svg" alt="License: GPL 2.0"></a>
  <a href="https://discord.gg/E4SQjXUkZy"><img src="https://img.shields.io/badge/Discord-Join%20Us-5865F2?logo=discord&logoColor=white" alt="Discord"></a>
  <a href="https://qm.qq.com/q/LAO7DKAWUC"><img src="https://img.shields.io/badge/QQ%E7%BE%A4-Join%20Us-12B7F5?logo=tencent-qq&logoColor=white" alt="QQ Group"></a>
</p>

LavaXEmu is a cross-platform LavaX virtual machine written in Rust. It loads `.lav` game programs and `.pac` packages through a pure-Rust bytecode interpreter and runs on the desktop, in RetroArch, and in the browser via EmulatorJS. The project is in early development, with LAV parsing, 117 bytecodes, 87 system API dispatches, indexed-color graphics, input, a deterministic clock and a memory virtual file system implemented.

## Features

- **LAV format support** — file header parsing and code/data segment loading
- **Stack-based bytecode VM** — 117 opcodes for arithmetic, control flow, memory access and system calls
- **System API bridge** — 87 firmware services for display, input, files, memory, audio and utilities
- **Indexed-color display** — 160×240 resolution with a 256-color palette and switchable monochrome themes
- **Virtual file system** — sandboxed file access with selective write-back
- **Save states and reset** — full machine snapshots plus runtime reset
- **Headless diagnostics** — frame-limited runs and PNG screenshots without a window
- **Three frontends** — standalone desktop window, libretro core and WebAssembly browser core with an [online player](https://AloysHF.github.io/LavaXEmu/play.html)

## Quick Start

Requires [Rust](https://www.rust-lang.org/tools/install) (stable). Game files are not included; supply legally obtained `.lav` or `.pac` programs separately.

```bash
cargo build --release -p lavaxemu
target/release/lavaxemu path/to/game.lav
```

- **Desktop**: [Standalone Emulator](docs/Standalone-Emulator.md) — installation, key mappings and CLI options
- **RetroArch**: [RetroArch Core](docs/RetroArch-Core.md) — installation, platforms and RetroPad mapping
- **Browser**: [EmulatorJS Core](docs/EmulatorJS-Core.md) — online player and self-hosting

## Documentation

- [Architecture](docs/architecture.md) — codebase structure, boot flow and execution model
- [Standalone Emulator](docs/Standalone-Emulator.md) — options, controls, headless and screenshot modes
- [RetroArch Core](docs/RetroArch-Core.md) and [Android](docs/Android-Libretro-Core.md) / [iOS](docs/iOS-Libretro-Core.md) / [EmulatorJS](docs/EmulatorJS-Core.md) cores
- [Game Corpus Workflow Audit](docs/Game-Corpus-Audit.md) — per-title verified workflow evidence
- [Game Compatibility](docs/Game-Compatibility.md) — supported profile, startup gallery and limitations
- [LavaX Format](docs/lavax-format.md) — format research notes
- [Contributing](docs/CONTRIBUTING.md) — development setup and PR process

## Acknowledgments

- [LavaXVM](https://github.com/leesoft-mirage/LavaXVM) — reference LavaX
  virtual machine implementation

## License

This project is licensed under the [GPL 2.0 License](LICENSE).
