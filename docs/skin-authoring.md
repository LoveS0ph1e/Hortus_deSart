# Skin Authoring Specification

Reference specification for packaging character outfits discovered by **Hortus deSart** under ModEngine 3 (`me3`).

---

## 1. Package Layout

Hortus deSart reads enabled `[[packages]]` entries from `ME3_LAUNCHER_HOST_CONFIG_PATH` (falling back to sibling directories of `Hortus_deSart/` when the environment variable is absent):

```text
MySkin/
├── wardrobe_skin.json          # Metadata and optional feel overrides
├── preview.png                 # Optional: slot thumbnail (512x580 recommended)
├── portrait.png                # Optional: detail card portrait (512x580 recommended)
├── backdrop.png                # Optional: right-shoulder transparent standing art
├── origin_logo.png             # Optional: transparent-background logo
└── parts/
    ├── am_m_4045.partsbnd.dcx
    ├── bd_m_4045.partsbnd.dcx  # Required primary archive
    ├── hd_m_4045.partsbnd.dcx
    ├── lg_m_4045.partsbnd.dcx
    ├── am_m_4045_l.partsbnd.dcx
    ├── bd_m_4045_l.partsbnd.dcx
    ├── hd_m_4045_l.partsbnd.dcx
    └── lg_m_4045_l.partsbnd.dcx
```

### `part_id` Conventions

- Use a 4-digit ID in `4000–4999` (disjoint from vanilla `5xxx` sets) to avoid VFS collisions between skin packages.
- Provide all 8 files (`{am,bd,hd,lg}_m_<id>[_l].partsbnd.dcx`). For single-mesh full-body outfits stored in `bd_m_<id>`, `am`/`hd`/`lg` may be empty shell archives.
- Keep `_l` mirrors at full texture resolution to preserve close-up fidelity during cutscenes and transitions.

---

## 2. `wardrobe_skin.json` Schema

Only `part_id` is required; omitted fields fall back to their defaults.

```json
{
  "schema_version": 1,
  "id": "example_skin",
  "name": "Example Skin",
  "name_zh": "示例外观",
  "part_id": 4045,
  "rarity": "gold",
  "hide_vanilla_head": true,
  "icon": "preview.png",
  "portrait": "portrait.png",
  "backdrop": "backdrop.png",
  "origin_logo": "origin_logo.png",
  "sound_profile": "duchess_darkness_heels",
  "blood_vfx": "blue",
  "suppress_ceramics": true,
  "footprint_decal": "feminine_boot"
}
```

### Core Fields

| Field | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `schema_version` | `u32` | `1` | Schema version. |
| `id` | `string` | folder name | Stable identifier used for ordering and logging. |
| `part_id` | `u16` | *(required)* | 4-digit armor ID matching `parts/bd_m_<part_id>.partsbnd.dcx`. |
| `name` | `string` | folder name | Primary display name (English and fallback). |
| `name_zh` | `string` | `name` | Simplified Chinese display name (`Language = zh`, or `auto` on Chinese Windows). |
| `rarity` | `"gold"` \| `"red"` | `"gold"` | Detail card tassel frame variant. |
| `hide_vanilla_head` | `bool` | `true` | Suppresses vanilla head/hair/face attachments (`FC`/`HR`/`FG`) while equipped. |

### Visual Asset Fields

Paths are resolved relative to the skin package root and decoded as 8-bit RGBA PNGs.

| Field | Recommended Dimensions | Rendering Behavior |
| :--- | :--- | :--- |
| `icon` | `512 × 580` (`1:1.13`) | Centered aspect-fill inside the `4 × 2` slot cell (`184 × 208` in 4K) beneath the slot metal frame. |
| `portrait` | `512 × 580` (`1:1.14`) | Centered aspect-fill inside the detail card tassel window (`239 × 274` in 4K). Falls back to `icon` when omitted. |
| `backdrop` | Transparent RGBA PNG | Drawn at `0.68` alpha (`150 ms` cross-fade) on the detail card's right shoulder (`4K x = 1970..2410, y = 444..826`). Transparent margins are trimmed automatically on upload. |
| `origin_logo` | Transparent RGBA PNG | Left-aligned below the skin name on the detail card. Requires true alpha transparency (`alpha_min == 0`). |

### Character-Feel Fields

All feel overrides apply strictly to the local player (`MainPlayer`) and default to `"inherit"`.

#### `sound_profile`

Overrides gameplay movement foley/footsteps and cutscene equipment movement audio.

- **Presets**: `"inherit"`, `"duchess_darkness_heels"`, `"light_cloth"`, `"leather_boots"`, `"heavy_armor"`, `"barefoot"`.
- **Custom object**:
  ```json
  "sound_profile": {
    "hero_id": 3,
    "hero_skin": 1,
    "shoes": 229,
    "tops": 139,
    "bottoms": 139
  }
  ```

#### `blood_vfx` & `suppress_ceramics`

- `blood_vfx`: `"inherit"` | `"red"` (`0`) | `"white"` (`1`) | `"blue"` (`2`).
- `suppress_ceramics`: `bool`. Defaults to `true` whenever `blood_vfx != "inherit"`; remaps Revenant's porcelain impact SFX material (`180 → 139`). Set `false` explicitly to retain ceramic sparks.

#### `footprint_decal`

- **Presets**: `"inherit"`, `"feminine_boot"` (`110`), `"boot"` (`111`), `"heavy_boot"` (`112`), `"talons"` (`161`), `"barefoot"` (`100`).
- **Custom ID**: `"footprint_decal": 110` or `{"custom": 110}`.

---

## 3. Optional Plugin Icons & Configuration

Place optional transparent PNGs and `config.ini` inside the ME3 Manager native companion folder `Hortus_deSart/hortus_desart/` so drag-and-drop profile imports copy them automatically alongside `hortus_desart.dll`:

- `appearance_icon.png`: Resampled to `148 × 148` and uploaded to Scaleform as a two-state tab icon (selected halo / unselected matte slate), and reused as an `18%` empty-slot silhouette. Falls back to the built-in mirror icon pair (`40335`/`40329`).
- `default_icon.png`: Rendered as a translucent emblem (`0.68` alpha) inside Slot 0 (**Default** / **默认外观**) and its detail card. Falls back to `MENU_In_Mark_05`.

Lookup order for each icon: `<dll_dir>/<name>` → `<dll_dir>/hortus_desart/<name>` → discovered skin package folders (and their sibling `Hortus_deSart/`). Configuration lookup prefers `<dll_dir>/hortus_desart/config.ini` and falls back to `<dll_dir>/hortus_desart.ini`.

---

## 4. Packaging Verification

1. Confirm `parts/bd_m_<part_id>.partsbnd.dcx` and all paired `_l` mirrors exist.
2. Verify all transparent PNGs (`origin_logo.png`, `backdrop.png`, `appearance_icon.png`, `default_icon.png`) have `alpha_min == 0`.
3. Validate the profile with `me3 profile show --file Launch_<Name>.me3` (exit code `0`).
4. Exclude runtime files (`state.json`, `hortus_desart.log`) from distributed archives.
