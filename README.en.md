<p align="center">
  <img src="assets/readme/banner-en.png" width="100%" alt="Baka Launcher — Public links in. Verifiable instances out.">
</p>

<p align="center">
  <a href="README.md">中文</a> · <b>English</b> · <a href="README.ja.md">日本語</a>
</p>

<p align="center">
  <a href="https://github.com/Poboking/baka-launcher/releases"><img src="https://img.shields.io/github/v/release/Poboking/baka-launcher?style=for-the-badge&amp;label=release&amp;labelColor=0f2244&amp;color=2e6fe4&amp;logo=github&amp;logoColor=white" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/Poboking/baka-launcher?style=for-the-badge&amp;label=license&amp;labelColor=0f2244&amp;color=2e6fe4" alt="License: GPL-3.0"></a>
  <a href="https://github.com/Poboking/baka-launcher/releases"><img src="https://img.shields.io/github/downloads/Poboking/baka-launcher/total?style=for-the-badge&amp;label=downloads&amp;labelColor=0f2244&amp;color=2e6fe4" alt="Total downloads"></a>
  <a href="https://github.com/Poboking/baka-launcher/stargazers"><img src="https://img.shields.io/github/stars/Poboking/baka-launcher?style=for-the-badge&amp;label=stars&amp;labelColor=0f2244&amp;color=2e6fe4&amp;logo=github&amp;logoColor=white" alt="GitHub stars"></a>
  <a href="https://github.com/Poboking/baka-launcher/commits/main"><img src="https://img.shields.io/github/last-commit/Poboking/baka-launcher?style=for-the-badge&amp;label=last%20commit&amp;labelColor=0f2244&amp;color=2e6fe4" alt="Last commit"></a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-2e6fe4?style=for-the-badge&amp;labelColor=0f2244" alt="Platform: Windows 10/11">
  <img src="https://img.shields.io/badge/Tauri-2-2e6fe4?style=for-the-badge&amp;logo=tauri&amp;logoColor=white&amp;labelColor=0f2244" alt="Tauri 2">
  <img src="https://img.shields.io/badge/Rust-stable-2e6fe4?style=for-the-badge&amp;logo=rust&amp;logoColor=white&amp;labelColor=0f2244" alt="Rust stable">
  <img src="https://img.shields.io/badge/React-19-2e6fe4?style=for-the-badge&amp;logo=react&amp;logoColor=white&amp;labelColor=0f2244" alt="React 19">
  <img src="https://img.shields.io/badge/TypeScript-7-2e6fe4?style=for-the-badge&amp;logo=typescript&amp;logoColor=white&amp;labelColor=0f2244" alt="TypeScript 7">
</p>


</p>

> **Era-series game launcher**: Includes 160+ Era game resources, automatic updates for the game itself, and consolidates a large amount of Koujou (dialogue) resources scattered across cloud drives.

<p align="center">
  ⭐ Please leave a Star while you're at it, nya~&nbsp;·&nbsp; <a href="https://github.com/Poboking/baka-launcher">Good nya!</a>
</p>

## Status

Under development. Available: instance host, eraTW detection and launch (including the `RuntimeDriver` driver layer), host commands for processes / logs / saves, content pack installation and diagnostics, Workshop (signed packages / index / dependency resolution), data root migration.

- Completed: P0 (schema v2, `core` boundaries, migration), P1 (Base/Instance, overlay hard links, zero writes to the original directory), P2 (manifest v2, BLAKE3 tree identity, read-only verification), P3 (online installation, SHA-1 checking, Range resume, no partial instances on failure), P4 (base version switching, overlay transactional snapshots, pre-launch save snapshots), P5 (Workshop package format and signing, `dir`/`https` sources, DFS dependency resolution), P6-1/2/3/5 (runtime contract, Emuera / direct launch / external runtime package drivers, CSV append pack merging), P7 (four views and visual system).
- Runtimes are not built in: `RuntimeDriver` only describes the host form (process / in-process); desktop ships its own process hosting, and other platforms await external runtime delivery (see `DESIGN.md` §19).
- Frontend: four views — Library / Instance details (Overview · Content packs · Saves · Logs) / Workshop / Task center; event-driven, no global polling.
- Not done: P6-4 Kotera desktop host (waiting on `kotera-host`), offline key backup. The release chain works: NSIS packaging, installer signing, Tauri updater (GitHub Releases + `latest.json`).

## Environment

- Windows 10/11
- Node 22+ / pnpm 11+
- Rust stable (MSVC toolchain)
- WebView2 Runtime

## Development

```powershell
pnpm install
pnpm tauri dev        # dev window, port 1420
pnpm build            # tsc --noEmit + vite build
pnpm copy:export      # export all player-facing copy to copy/zh-CN.json

cargo test --manifest-path src-tauri\Cargo.toml --lib
pnpm tauri build      # NSIS installer
```

The real-corpus smoke test is `#[ignore]` by default:

```powershell
$env:BAKA_SMOKE_GAME='D:\Game\eratw\<your eraTW directory>'
cargo test --manifest-path src-tauri\Cargo.toml --lib smoke_real_eratw_launch -- --ignored --nocapture
```

## Documentation

- `DESIGN.md` — implementation design: domain model, storage, runtime, Workshop, performance budget, stage acceptance
- `AGENTS.md` — collaboration rules: architecture hard rules, test admission, verification matrix, commit discipline

## License

GPL-3.0, see `LICENSE`.
