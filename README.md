# Hortus deSart

[中文版](README_zh.md)

**Hortus deSart** is a zero-invasion in-game wardrobe plugin for *Elden Ring: Nightreign*, built for [ModEngine 3](https://github.com/garyttierney/me3).

It appends an **Appearance** (`外观`) tab to the end of the game's native menu bar. Any skin packaged under an independent 4-digit part ID can be hot-swapped live across all ten Nightfarers — without replacing vanilla outfit slots, modifying `regulation.bin` or `.gfx` files, or writing to save data.

## Features

| Area | Details |
| :--- | :--- |
| **Native menu integration** | Appends an **Appearance** tab to `MainDialog` at runtime, preserving native tab scrolling, free cursor movement, and hover/confirm chimes; optionally injects `appearance_icon.png` directly into Scaleform (falls back to a built-in mirror icon). |
| **1:1 native layout** | Aligns to the left-side Equipment drawer (`4 × 2` grid, scrollable past 8 skins) and Weapon Detail Card via a centered 4K stage across `16:9`, `16:10`, and `21:9` displays. Hover or use arrow keys to preview; left-click, `Enter`, or `F` to equip. |
| **Runtime assets & HDR** | Reads vanilla `SB_In_Game_0/1` BC7 textures and Scaleform `DefineFont3` vector glyphs on demand without bundled keys or assets; adapts automatically to SDR and HDR (`R10G10B10A2` ST.2084 PQ and `R16G16B16A16F` scRGB). |
| **Character feel** | Optional `sound_profile` (e.g. Duchess Darkness's crisp high-heel clicks), `blood_vfx` (red / blue / white), `suppress_ceramics` (suppresses La Creatura's ceramic hit sparks), and `footprint_decal` (boots / talons / barefoot). All fields default to `inherit`. |
| **Fallback & headless mode** | IME-safe hardware-scancode hotkeys (`Ctrl+'`, `Ctrl+/`, `Ctrl+\`) work outside menus and mid-action; setting `OverlayUI = 0` skips DX12 hooking completely for pure-hotkey use. |

## Installation

Hortus deSart loads as a single native DLL under ModEngine 3 (`me3`).

- **ME3 Manager**: Drag the plugin `.zip` (or a bundled skin `.zip`) directly into the window and click **Merge** when prompted (`Hortus_deSart/hortus_desart/` is imported alongside the DLL automatically).
- **CLI / manual profile**: Place the plugin folder and compatible skin folders beside a `.me3` profile:

```text
ProfileDir/
├── Launch_Nightreign.me3
├── Hortus_deSart/
│   ├── hortus_desart.dll
│   └── hortus_desart/
│       ├── config.ini
│       ├── appearance_icon.png   # optional: top tab icon
│       └── default_icon.png      # optional: emblem for the Default slot
└── ExampleSkin/
    ├── wardrobe_skin.json
    ├── preview.png
    └── parts/
        ├── am_m_4045.partsbnd.dcx
        ├── bd_m_4045.partsbnd.dcx
        ├── hd_m_4045.partsbnd.dcx
        ├── lg_m_4045.partsbnd.dcx
        └── *_l.partsbnd.dcx
```

Minimal `.me3` profile:

```toml
profileVersion = "v1"

[[supports]]
game = "nightreign"

[[natives]]
path = "./Hortus_deSart/hortus_desart.dll"

[[packages]]
id = "ExampleSkin"
path = "./ExampleSkin"
```

Launch via `me3 launch --profile Launch_Nightreign.me3` (or double-click the `.me3` file if file associations are set).

## Controls & configuration

Press `Esc` in-game to open the menu, then navigate to the trailing **Appearance** tab with `F2`, `RB`, or your mouse:

- **Hover / Arrow keys**: Preview a slot in the detail card.
- **Left-click / `Enter` / `F`**: Equip the focused skin (Slot 0 restores Default).
- **`R`**: Reset the current Nightfarer to its vanilla outfit while the panel is open.
- **Fallback hotkeys** (available outside menus and mid-action):
  - `Ctrl+'` — Toggle standalone panel
  - `Ctrl+/` — Cycle to the next skin
  - `Ctrl+\` — Reset to the vanilla outfit

Configuration lives in `Hortus_deSart/hortus_desart/config.ini` (a flat `Hortus_deSart/hortus_desart.ini` beside the DLL is also recognized as a fallback):

```ini
[General]
OverlayUI = 1
Language = auto
HdrPaperWhiteNits = 200.0

[Hotkeys]
TogglePanel = Ctrl+'
CycleNext = Ctrl+/
ResetVanilla = Ctrl+\
```

- `OverlayUI`: Set `0` for pure-hotkey mode with no DX12 renderer attached.
- `Language`: `auto`, `en`, or `zh`.
- `HdrPaperWhiteNits`: UI paper-white reference brightness in HDR mode (`80.0`–`400.0`).

## Building from source

Requires Windows, the stable Rust toolchain (`x86_64-pc-windows-msvc`), and Visual Studio C++ Build Tools with the Windows 11 SDK.

```powershell
cargo test --workspace
cargo build --release
```

The built DLL is written to `target/release/hortus_desart.dll`.

Optional `#[ignore]` live tests verify AOB signatures and archive extraction read-only against a local retail client. Set `NIGHTREIGN_GAME_DIR` if your `Game` folder is outside standard Steam paths:

```powershell
cargo test -p hortus_desart -- --ignored --nocapture
```

## Documentation

| Doc | Topic |
| :--- | :--- |
| [`docs/skin-authoring.md`](docs/skin-authoring.md) | Skin package format (`wardrobe_skin.json`, visual assets, feel presets, packaging checklist) |
| [`docs/architecture.md`](docs/architecture.md) | Technical architecture (engine hooks, native Scaleform integration, `DefineFont3`, DX12 HDR) |

## Example skin

- [Leva (Girls' Frontline 2) — Hortus deSart Package](https://github.com/LoveS0ph1e/Hortus_deSart_Leva): standalone reference skin package (external repository, not included in this source tree).

## Acknowledgments & Notice

- `vendor/hudhook/` contains a minimally patched MIT-licensed [`hudhook`](vendor/hudhook/LICENSE) (`0.8.3`, `Copyright (c) 2020-2024 Andrea Venuta`) adding dynamic DX12 swap-chain formats, ST.2084 PQ / scRGB HDR output, and selective input filtering.
- Built for [ModEngine 3](https://github.com/garyttierney/me3) by Gary Tierney and its modding ecosystem.
- This repository contains no copyrighted game assets, textures, fonts, models, or third-party artwork. *Elden Ring: Nightreign* is a trademark of FromSoftware, Inc. and Bandai Namco Entertainment Inc.; this project is an independent, non-commercial community tool with no official affiliation.
