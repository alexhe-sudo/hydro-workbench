# hydro-workbench

English | [简体中文](README.zh-CN.md)

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

A desktop workbench for water distribution and urban drainage network hydraulic modeling, built with Rust, Tauri v2, Vue 3, and MapLibre GL. Hydraulic simulations run in isolated worker processes statically linked against native C engines [EPANET 2.2](https://github.com/OpenWaterAnalytics/EPANET) and [SWMM 5.2.4](https://github.com/USEPA/Stormwater-Management-Model).

> **Status**: Early development (`0.1.0`). Currently developed and tested on Windows x64 (MSVC).

## Features

- **Lossless `.inp` round-tripping & Patch DSL**: Preserves original comments, formatting, and unmodeled sections. Parameter edits are previewed, frozen, and applied to derived scenarios without mutating the source model.
- **Isolated native solvers**: Runs EPANET 2.2 and SWMM 5.2.4 in short-lived worker processes with dedicated working directories and Windows Job Object process-tree cleanup. Supports EPANET DDA vs. derived PDA comparison and SWMM continuity error verification.
- **Four-axis evaluation & `.docx` report export**: Tracks execution status, numerical health, engineering compliance, and data sufficiency independently, and populates editable Word calculation books from `.docx` templates.
- **Single-writer host service & REST / MCP gateway**: `hydro-server` manages SQLite (WAL) persistence, crash recovery, and event streams, exposing project-scoped bearer auth, manual patch approval, and a local `hydro-mcp-stdio` proxy.
- **Desktop UI**: Interactive network map (MapLibre GL), scenario tree, attribute inspection, comparison charts (ECharts), and report export via Tauri v2.

## Repository Layout

```text
.
├── crates/
│   ├── hydro-domain/   # Domain models, lossless .inp codec, Patch DSL, units/catalogs, rules, cost estimation
│   ├── hydro-host/     # Single-writer server (hydro-server), SQLite(WAL) storage, scheduler, Word generator, REST/MCP & stdio proxy
│   └── hydro-worker/   # Isolated solver executable linking EPANET 2.2 / SWMM 5.2.4 C APIs and upstream Output APIs
├── apps/
│   └── desktop/        # Tauri v2 desktop shell + Vue 3 / TypeScript / MapLibre GL frontend
├── native/             # Pinned EPANET / SWMM upstream sources, auditable patches, and SHA-256 build manifests
├── templates/          # Word (.docx) report templates, baseline rules, and sample unit-price books
└── fixtures/           # EPANET / SWMM reference models and regression fixtures
```

## Prerequisites

- **OS**: Windows x64
- **Rust**: Toolchain supporting Edition 2024 (`cargo`, `rustc`, `rustfmt`, `clippy`)
- **C/C++ Build Tools**: Visual Studio 2019 or 2022 (MSVC C++ toolset + Windows SDK) and CMake >= 3.15
- **Frontend** (for the desktop app): Node.js and `pnpm`
- **Git**: Required by `hydro-worker/build.rs` to apply upstream C patches via `git apply --no-index` in `OUT_DIR`

> **Note**: Clone this repository to an **ASCII-only path** (no non-ASCII characters or spaces) to avoid MSVC/CMake and narrow-character file path issues. `.gitattributes` disables line-ending conversion for `.inp` files and `native/` upstream sources so SHA-256 build verification remains intact across platforms.

## Building & Testing

From the repository root:

```powershell
# Build host server, solver worker, and desktop backend
cargo build --locked -p hydro-host -p hydro-worker -p hydro-desktop

# Formatting and lint checks
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings

# Run workspace test suite (compiles native EPANET / SWMM static libraries)
cargo test --locked --workspace --no-fail-fast
```

Frontend typecheck and build (`apps/desktop`):

```powershell
cd apps/desktop
pnpm install
pnpm build
```

## Documentation

- [Host Server, REST API & MCP Gateway](crates/hydro-host/GATEWAY.md) *(Chinese)*
- [EPANET 2.2 / SWMM 5.2.4 Native Build & Solver Semantics](native/README.md) *(Chinese)*
- [Test Fixtures](fixtures/README.md) *(Chinese)*
- [Report Templates & Rule Configurations](templates/README.md) *(Chinese)*

## License & Third-Party Notices

Licensed under the [Apache License, Version 2.0](LICENSE). Please retain the [NOTICE](NOTICE) file when redistributing.

This repository bundles and statically links the following third-party sources under `native/`:

- **EPANET 2.2**: MIT License — see [native/epanet/upstream/LICENSE](native/epanet/upstream/LICENSE) and [AUTHORS](native/epanet/upstream/AUTHORS).
- **SWMM 5.2.4**: Public Domain (USEPA) — see [native/swmm/upstream/README.md](native/swmm/upstream/README.md).
