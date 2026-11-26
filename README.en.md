[中文](README.md) | English | [日本語](README.ja.md)

# vrm-ctl

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

A local automation tool for **VRoid Studio** on Windows and macOS with both a **CLI** and an **MCP Server (stdio)** interface. Automate avatar sculpting, preset selection, color and texture editing, multi-view review and reference comparisons, `.vroid` saving, and `.vrm` export from scripts or AI agents.

> **Prerequisites & Disclaimer**
> - **Supported Platforms**: Windows 10/11 (`x86_64`) and macOS (Apple Silicon `arm64` / `x86_64`).
> - **Unofficial Project**: `vrm-ctl` is an independent third-party tool and is not affiliated with, authorized, or endorsed by **pixiv Inc.** (VRoid / VRoid Studio) or the **VRM Consortium** (VRM).
> - **VRoid Studio Required**: This repository does not bundle or redistribute any VRoid Studio binaries, 3D models, textures, or presets. Install VRoid Studio from the [official VRoid website](https://vroid.com/studio) or Steam first. For custom installation paths, set `VROID_STUDIO_EXE` on Windows or `VROID_STUDIO_APP` (or `VROID_STUDIO_EXE`) on macOS.
> - **Local Use & Compliance**: Operates only on your locally installed VRoid Studio without modifying its installation directory. You are responsible for complying with the target software's terms of use and applicable laws.

## Features

- **Model Lifecycle & Multi-Instance**: Launch VRoid Studio, create base avatars (`female` / `male`), open/save/close `.vroid` files, undo/redo (`undo` / `redo`), quit cleanly (`quit`), browse and open Start Screen models, clean temporary or missing recent entries (`clean-recents` / `--ephemeral`), and isolate multiple instances (`--new-instance`, `--pid`).
- **Sculpting & Height Control**: Search, reset, and batch-edit face, body, clothing, general, and expression parameters (`params` / `set` / `reset`) using stable cross-language keys regardless of VRoid Studio's UI language, with extended range (`--overdrive`) and centimeter-accurate height adjustment (`height` / `--tolerance-cm`).
- **Presets & Thumbnail Sheets**: List and apply presets across face, hair, clothing, and body categories (`presets` / `apply-preset`), and generate numbered preset thumbnail contact sheets (`preset-sheet`) for fast visual selection.
- **Colors & Textures**: Inspect and update skin, eye, hair, clothing, and material colors (`colors` / `set-color`); unlock editable textures and materials (`unlock-textures`); export and import PNG textures by slot (`--slot`) or ID (`export-texture` / `import-texture`); and generate and verify fully transparent textures (`transparent-texture`).
- **Hair, Accessories, Expressions & Camera**: Configure hair and accessories (`hair` / `accessories`), switch facial expressions (`expression`), and control preview camera views (`camera`).
- **Screenshots, Multi-View Review & Reference Comparison**: Capture perspective or orthographic (`--ortho`) screenshots with optional transparent backgrounds (`--transparent`) via `screenshot`, generate multi-angle review sheets (`review`), and produce side-by-side plus silhouette overlay comparisons against 2D reference images (`compare`).
- **VRM Export**: Export characters to VRM 1.0 or VRM 0.x (`export-vrm`) with metadata, mesh/texture optimization, and hair combination options (`--hair-combination`).
- **Character Audit & Declarative Batch Workflow**:
  - `audit`: Verify active character state, height, colors, texture transparency, and exported VRM files (humanoid bones, meshes, T-pose alignment, and opacity assertions).
  - `spec`: Run end-to-end character builds from a single JSON spec covering source model, presets, parameters, height, colors, textures, saving, VRM export, and auditing. CLI commands also support `--file` JSON input and `--out-json` structured output.
- **MCP Server (`vrm-ctl mcp`)**: Exposes **36 structured tools** and a sculpting guide prompt over `stdio`, with multi-instance `pid` targeting and native `image/png` responses for screenshots, preset sheets, review grids, and reference comparisons.

## Build & Setup

Requires the Rust toolchain:

```bash
cargo build --release
```

Build output paths:
- **Windows**: `target\release\vrm-ctl.exe`
- **macOS**: `target/release/vrm-ctl`

Verify your local VRoid Studio installation and environment with:

```bash
vrm-ctl doctor
```

## Quick Start (CLI)

```bash
# 1. Launch VRoid Studio and create a female base avatar (add --new-instance for a separate window)
vrm-ctl launch --create female

# 2. Render a numbered hair preset thumbnail sheet, then apply a preset by index
vrm-ctl preset-sheet hair -c HairSet --limit 20 -o hair_presets.png
vrm-ctl apply-preset --area hair --category HairSet --index 15

# 3. Search and update sculpting parameters and height (also supports --file JSON input)
vrm-ctl params face --search chin
vrm-ctl set --overdrive EyeScaleX=0.18 ChinRoundness=0.35
vrm-ctl set --file changes.json
vrm-ctl height 160

# 4. Unlock, export/import textures, and update colors
vrm-ctl export-texture --slot Iris --unlock -o iris.png
vrm-ctl import-texture --slot Iris -i custom_iris.png
vrm-ctl set-color "colors/FaceSkin/MainColor=#FFF0E9"

# 5. Capture an orthographic review sheet, compare with a 2D reference, and export VRM 1.0
vrm-ctl review --ortho -o review_ortho.png
vrm-ctl compare --ref ref_sheet.jpg --crop 0,0,700,2048 --view full_front -o compare.png
vrm-ctl export-vrm ./output/character.vrm --vrm-version 1

# 6. Clean temporary or stale entries from the Start Screen recents list
vrm-ctl clean-recents
```

## Declarative Workflow (`spec`)

Run an entire character build pipeline in one command with `vrm-ctl spec --file character.json` (optionally `--quit-after`):

```json
{
  "source": { "create": "female" },
  "presets": [
    { "action": "apply", "preset_id": "face/EyeSet/6815d16be2f251ecf3dd6d1aa9615186f82f70a0.transferablegroup" },
    { "action": "clear_preset", "preset_id": "clothing/Tops/none" },
    { "action": "transparent_texture", "categories": ["InnerTop", "InnerBottom"], "verify": true }
  ],
  "params": [
    { "domain": "body", "changes": [{ "id": "body/WholeBody/003", "value": 0.20 }] },
    { "domain": "face", "changes": [{ "id": "EyeScaleX", "value": 0.12 }] }
  ],
  "height_cm": 158.0,
  "colors": {
    "colors/FaceSkin/MainColor": "#FFF0E9",
    "colors/BodySkin/MainColor": "#FFF0E9",
    "colors/Iris/RightEye": "#8EB8E0",
    "colors/Iris/LeftEye": "#F5B427"
  },
  "textures": [
    { "slot": "Iris", "path": "./custom_iris.png" }
  ],
  "save_vroid": { "path": "./output/character.vroid", "overwrite": true },
  "export_vrm": { "path": "./output/character.vrm", "version": 1 },
  "audit": {
    "assert_transparent": ["InnerTop", "InnerBottom"],
    "assert_vrm_opaque": ["Body"],
    "expected_height_cm": 158.0,
    "assert_vrm_t_pose": true
  }
}
```

## MCP Configuration

macOS:

```json
{
  "mcpServers": {
    "vrm-ctl": {
      "command": "<path-to-vrm-ctl>/target/release/vrm-ctl",
      "args": ["mcp", "--auto-launch"]
    }
  }
}
```

Windows:

```json
{
  "mcpServers": {
    "vrm-ctl": {
      "command": "<path-to-vrm-ctl>\\target\\release\\vrm-ctl.exe",
      "args": ["mcp", "--auto-launch"]
    }
  }
}
```

## License

Licensed under the [Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE) for trademark disclaimers and third-party notices.
