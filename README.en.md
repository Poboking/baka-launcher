<p align="center">
  <img src="src-tauri/icons/128x128@2x.png" width="104" height="104" alt="Baka Launcher icon">
</p>

# Baka Launcher

[中文](README.md) · English · [日本語](README.ja.md)

An era-series game launcher: turns public release links into launchable, verifiable, rollback-capable local instances.

First release: eraTW + Emuera; the architecture is designed for the final form of multiple games, a creative Workshop, and external runtimes. The launcher does not embed an engine; it only handles instances, verification, and rollback.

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