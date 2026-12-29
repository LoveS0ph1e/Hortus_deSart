# Technical Architecture

Hortus deSart is a single-DLL Rust (`cdylib`) plugin loaded by ModEngine 3 (`me3`). Runtime hooks are resolved through unique AOB patterns (`hits == 1`) across executable `.text` sections and installed via `minhook 0.9`.

---

## Module Map

```text
crates/hortus_desart/src/
├── lib.rs             # DllMain worker bootstrap
├── config.rs          # INI parser and serializer
├── i18n.rs            # EN/ZH string table and locale resolution
├── discovery.rs       # ME3 attach-config parser and wardrobe_skin.json loader
├── state.rs           # Per-hero persistence (state.json) and disk existence check
├── input.rs           # Scan-code hotkey polling and selective WndProc filtering
├── hooks/
│   ├── mod.rs         # PE .text enumerator, AOB scanner, RIP/rel32 resolvers
│   ├── parts.rs       # Outfit hot-swap hooks and MainPlayer isolation
│   ├── menu.rs        # CS::MainDialog tail tab, Scaleform RawImage icon, MenuSE
│   └── feel.rs        # Footstep/foley, cutscene audio, blood VFX, footprint decals
├── assets/
│   ├── mod.rs         # Game/ME3 cache path resolution and asset loader
│   ├── bhd5.rs        # ME3 .bhd.zz BHD5 parser, Windows CNG AES-128-ECB, Oodle DCX
│   ├── sblyt.rs       # Scaleform TextureAtlas XML parser (SB_In_Game_0/1)
│   └── font_gfx.rs    # SWF DefineFont3 vector glyph rasterizer and serif fallback
├── render/
│   ├── mod.rs         # hudhook DX12 attach and cursor-unlock atomic bridge
│   ├── hdr.rs         # ST.2084 PQ / scRGB transfer math and swap-chain color cache
│   └── dx12_tex.rs    # Hardware BC7 DDS and fence-synced RGBA8 texture pool
└── ui/
    ├── mod.rs
    ├── layout.rs      # Centered 16:9 4K stage geometry (16:9 / 16:10 / 21:9)
    └── appearance.rs  # ImguiRenderLoop wardrobe drawer and detail card

vendor/hudhook/        # Patched hudhook 0.8.3 (MIT)
```

---

## 1. Initialization & Fault Isolation

- **Loader-lock separation**: `DllMain` calls `DisableThreadLibraryCalls` and spawns a dedicated worker thread for configuration loading, skin discovery, AOB scanning, retail asset loading, and hook attachment.
- **Headless early return**: When `OverlayUI = 0`, initialization completes before attaching `hudhook`, keeping only outfit hooks, character-feel hooks, and scan-code hotkeys active.
- **Non-fatal subsystems**: Core outfit hooks (`hooks/parts.rs`) are required; native menu integration, Scaleform custom icon upload, menu SE, and character-feel hooks each validate their own AOBs independently and degrade cleanly if a signature changes.

---

## 2. Outfit Hot-Swap Pipeline (`hooks/parts.rs`)

- **Local-player scoping**: `PartsRequestManager::ProcessRequests` is intercepted only when `req_mgr == [MainPlayer + 0x678]` resolved via `WorldChrMan`.
- **Thread-local RAII guard**: Active override state is scoped to a single `ProcessRequests` call and unconditionally restored on return or unwind:
  - `BuildProtectorPartName` rewrites `HD`/`BD`/`AM`/`LG` stems (preserving `_L` suffixes) through `FD4BasicHashString::append_wstr`.
  - `BuildFaceHairPartName` returns `0` when `hide_vanilla_head` is enabled.
  - The three `invisibleFlag` getters return `0`.
- **Idle-frame reload trigger**: On selection or Nightfarer change, once `async_handle == 0`, `commit_countdown == 0`, and `defer_state != 2`, the detour sets `[req_mgr + 0x20] = 1` and flips `[req_mgr + 0x22] = gender ^ 1` so all four armor slots rebuild immediately.
- **Missing-package guard**: `WardrobeState` checks `parts/bd_m_<part_id>.partsbnd.dcx` on disk before returning an override, automatically falling back to vanilla if a package was removed.

---

## 3. Native Menu, Scaleform Icon & Menu SE (`hooks/menu.rs`)

- **Dynamic tail-tab append**: Hooks `TabBar::FindIndexByTabId` (called from `CS::MainDialog` construction), `CS::MainDialog::~MainDialog`, and `TabListDataSource::PushBack` to append a `tab_id = 0x4844` (`factory = NULL`) entry at the end of the runtime tab vector. Scaleform manages switching, tab scrolling, child-dialog visibility, cursor state, and dismissal.
- **Scaleform `RawImage` upload**: Hooks `CS::ScaleformTexRepositoryImp::LookupIcon` for synthetic IDs `49999` (selected) and `49998` (unselected), allocating `Scaleform::Render::RawImage` (`R8G8B8A8_UNORM`) and `CS::ScaleformImageResource` on Scaleform's heap for upload on Scaleform's D3D12 render thread. Cached references are released after `~MainDialog` detaches.
- **Main-thread Menu SE dispatch**: DX12 UI interactions write hover (`se_id = 0`) and confirm (`se_id = 100`) requests into a lock-free `AtomicU32` (confirm takes precedence over hover within the same frame). A detour on `MenuSE_Flush` drains the atomic and invokes `PlayMenuSE` on the game's main thread immediately before the original flush executes.

---

## 4. Runtime Retail Assets, Glyphs & DX12 HDR (`assets/`, `render/`, `ui/`)

- **BHD5 / DCX extraction**: Reads ME3's cached `%LOCALAPPDATA%\garyttierney\me3\cache\*.bhd.zz` headers (raw deflate), decrypts ranges via Windows CNG (`bcrypt.dll`, AES-128-ECB), and decompresses `DCX_KRAK` via the process-resident `oo2core_9_win64.dll`.
- **BC7 UI sprites**: Extracts `SB_In_Game_0` and `SB_In_Game_1` (`4096 × 4096`, `DXGI_FORMAT_BC7_UNORM`) and uploads mip-0 directly to DX12 SRVs with 256-byte pitch alignment.
- **`DefineFont3` rasterization**: Reads `/font/{EU_Std,SimplifiedChinese}/font.gfx`, rewrites the `GFX` header to standard SWF, parses `Tag 75 DefineFont3` shapes with `swf`, and rasterizes glyphs lazily via `tiny-skia` into a `1024 × 1024` RGBA8 dynamic atlas (falling back to Windows serif fonts `georgia.ttf` / `simsun.ttc`).
- **HDR & stage geometry**: Patched `vendor/hudhook` tracks swap-chain `DXGI_FORMAT` and color space (`G2084` PQ / `G10` scRGB), rebuilds PSOs dynamically, and renders premultiplied alpha. All layout coordinates map through a centered `16:9` `3840 × 2160` stage matching `/menu/02_013_Equip.gfx` and `/menu/01_121_ItemSummary_Weapon.gfx`.

---

## 5. Character-Feel Hooks (`hooks/feel.rs`)

Eight non-fatal hooks, each gated on `MainPlayer`:

1. **Gameplay movement audio**: `EmitChrMovementSound`, `Footstep_ArgsBuilder`, and `ArmorFoley_ArgsBuilder` (coordinated via thread-local RAII state).
2. **Cutscene movement audio**: `CSRemoSeAct::UpdatePlayerEquipSoundParams`.
3. **Blood VFX & ceramic suppression**: `GetDefenseMaterialVariation` (`0 = Red`, `1 = White`, `2 = Blue`) and `GetDefenseMaterialSfx` (`slot == 1 && 180 → 139`).
4. **Footprint decals**: `GetPlayerFootDecalInfo` and `GetChrFootDecalId`.
