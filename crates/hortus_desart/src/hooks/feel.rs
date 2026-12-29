use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use minhook::MinHook;

use crate::discovery::{SkinFeelConfig, SoundProfile};
use crate::hooks::{enumerate_pe_text_sections, resolve_rel32_call, resolve_rip_rel32, scan_aob};

// ============================================================================
// Retail Material & Offset Constants (`nightreign.exe`, TimeDateStamp=0x69E0DC2A)
// ============================================================================

/// `EquipParamProtector::defenseMaterialSfx2` slot index (`edx == 1`).
const DEFENSE_MATERIAL_SFX_SLOT_2: u32 = 1;
/// `defenseMaterialSfx2` material ID for porcelain/ceramic doll hit sparks (`_180_Ceramics`).
const DEFENSE_MATERIAL_CERAMICS: u32 = 180;
/// `defenseMaterialSfx2` sentinel ID for no secondary hit VFX (`_139_None` / `0x8B`).
const DEFENSE_MATERIAL_NONE: u32 = 139;

/// `EquipParamProtector` material IDs used by Wwise `PlayerShoes`, `Tops`, and `Bottoms` switches.
const MATERIAL_LEATHER_BOOTS: u16 = 108;
const MATERIAL_FLESH_BARE: u16 = 109;
const MATERIAL_HEAVY_IRON: u16 = 112;
const MATERIAL_CLOTH: u16 = 113;

/// Wwise `HeroId` / `HeroSkin` switch values for dedicated footstep branches.
const HERO_ID_WILDCARD: u8 = 0;
const HERO_SKIN_DEFAULT: u8 = 0;
const HERO_ID_DUCHESS: u8 = 4;
const HERO_SKIN_DARKNESS: u8 = 20;

/// `CSRemoSeAct` field offsets (verified from `0x00BC2E20..0x00BC2F19`).
const REMO_SE_IS_LOCAL_PLAYER_OFFSET: usize = 0x301; // u8: IsForceRefLocalPlayerEquipData
const REMO_SE_TOPS_OFFSET: usize = 0x338; // u16: BD defenseMaterial1
const REMO_SE_BOTTOMS_OFFSET: usize = 0x33A; // u16: LG defenseMaterial1
const REMO_SE_PLAYER_SHOES_OFFSET: usize = 0x33C; // u16: LG footMaterialSe / fallback
const REMO_SE_HERO_ID_OFFSET: usize = 0x33F; // u8: PlayerIns::GetHeroId()
const REMO_SE_HERO_SKIN_OFFSET: usize = 0x340; // u8: PlayerIns::GetHeroSkinId()

/// `CSPlayerMaterialModule` -> owning `ChrIns*` (`PlayerIns*`) offset (verified from `0x0042C120`).
const MATERIAL_MODULE_OWNER_OFFSET: usize = 0x08;

// ============================================================================
// Verified Retail AOB Signatures (`nightreign.exe`, TimeDateStamp=0x69E0DC2A)
// Every signature resolves with strict `hits == 1` across all `.text` sections
// (combining prologue AOBs with callee semantic verification where needed).
// ============================================================================

/// Gameplay footstep & armor/cloth foley emitter (`0x004C4020`, clean MSVC prologue, hits == 1).
/// Receives `rdx = ChrIns*` (`PlayerIns*`), fetches material/hero/skin params, and dispatches
/// to `Footstep_ArgsBuilder` (`0x00F09050`) and `ArmorFoley_ArgsBuilder` (`0x00F08F00`).
const AOB_EMIT_CHR_MOVEMENT_SOUND: &str =
    "48 89 5C 24 18 4C 89 4C 24 20 48 89 4C 24 08 55 56 57 41 54 41 55 41 56 41 57 \
     48 8D 6C 24 F0 48 81 EC 10 01 00 00 4D 8B F0 48 8B FA 4C 8B F9";

/// Wwise footstep DialogueEvent argument builder (`0x00F09050`, clean MSVC prologue, hits == 1).
/// Signature: `(vec, hero_id: u8, hero_skin: u8, shoes: u16, def_mat: u32)`.
const AOB_FOOTSTEP_ARGS_BUILDER: &str =
    "48 89 5C 24 08 48 89 74 24 18 57 48 83 EC 20 48 8B D9 0F B6 D2 B1 0C \
     41 0F B7 F1 41 0F B6 F8 E8 ?? ?? ?? ??";

/// Wwise armor/cloth foley DialogueEvent argument builder (`0x00F08F00`, clean prologue, hits == 1).
/// Signature: `(vec, hero_id: u8, hero_skin: u8, tops: u32, bottoms: u32, def_mat: u32)`.
const AOB_ARMOR_FOLEY_ARGS_BUILDER: &str =
    "48 89 5C 24 08 48 89 74 24 18 57 48 83 EC 20 48 8B D9 0F B6 D2 B1 0C \
     41 0F B6 F8 41 8B F1 E8 ?? ?? ?? ??";

/// Cutscene (`CSRemoSeAct`) equip sound parameter refresher (`0x00BC2E20`, clean prologue, hits == 1).
const AOB_UPDATE_REMO_EQUIP_SOUND: &str =
    "48 89 5C 24 08 48 89 6C 24 10 48 89 74 24 18 57 41 56 41 57 48 83 EC 30 \
     4C 8B F1 80 B9 01 03 00 00 00 0F 84 ?? ?? ?? ?? 48 8B 35 ?? ?? ?? ??";

/// `CSPlayerMaterialModule` 0-arg `ChrAsm` getter thunk shape (`0x0045ABF0` plus two sibling getters).
/// Disambiguated uniquely to `GetDefenseMaterialVariation` (`0x0045ABF0`) by following the tail-jump
/// `E9` at `+0x1C` -> verifying BD slot read (`[rcx+0xE0]`) and final `E8` reading `[rax+0xE2]`.
const AOB_MATERIAL_MODULE_0ARG_THUNK: &str =
    "48 83 EC 28 E8 ?? ?? ?? ?? 48 8B C8 48 8B 10 FF 92 48 02 00 00 48 8B C8 48 83 C4 28 E9 ?? ?? ?? ??";
const MATERIAL_MODULE_0ARG_JMP_OFFSET: usize = 0x1C;

/// `CSPlayerMaterialModule::GetDefenseMaterialSfx` (`0x0045ABC0`, clean prologue, hits == 1).
/// Cross-verified by following the tail-jump `E9` at `+0x24` -> verifying BD slot read (`[rcx+0xE0]`)
/// and callee reading `word [rax+0x108]` (`defenseMaterialSfx2`).
const AOB_GET_DEFENSE_MATERIAL_SFX: &str =
    "40 53 48 83 EC 20 8B DA E8 ?? ?? ?? ?? 48 8B C8 4C 8B 00 41 FF 90 48 02 00 00 \
     48 8B C8 8B D3 48 83 C4 20 5B E9 ?? ?? ?? ??";
const DEFENSE_MATERIAL_SFX_JMP_OFFSET: usize = 0x24;

/// TAE auto foot-effect decal info builder (`0x00443840`, clean MSVC prologue, hits == 1).
/// Signature: `(out_info: *mut FootDecalInfo, player_ins: *mut u8) -> *mut FootDecalInfo`.
const AOB_GET_PLAYER_FOOT_DECAL_INFO: &str =
    "40 53 55 56 57 41 56 48 83 EC 50 48 8B F1 48 8B DA \
     48 8D 8C 24 98 00 00 00 E8 ?? ?? ?? ?? 45 33 F6";

/// TAE explicit foot decal ID builder (`0x00443A70`, clean MSVC prologue, hits == 1).
/// Signature: `(out_decal_id: *mut i32, chr_ins: *mut u8, slot_idx: u32) -> *mut i32`.
const AOB_GET_CHR_FOOT_DECAL_ID: &str =
    "48 89 5C 24 10 48 89 74 24 18 57 48 83 EC 50 48 8B 02 48 8B F9 \
     C7 01 FF FF FF FF 41 8B F0 48 8B CA 48 8B DA FF 90 18 01 00 00";

/// Instruction byte sequences used for semantic cross-verification of callee getters.
const INSN_READ_CHR_ASM_BD_ID: &str = "8B 99 E0 00 00 00"; // mov ebx, dword ptr [rcx + 0xE0]
const INSN_READ_DEF_MAT_VARIATION: &str = "0F B6 80 E2 00 00 00"; // movzx eax, byte ptr [rax + 0xE2]
const INSN_READ_DEF_MAT_SFX2: &str = "0F B7 80 08 01 00 00"; // movzx eax, word ptr [rax + 0x108]
const INSN_READ_FOOT_DECAL_BASE1: &str = "8B 8A 10 01 00 00"; // mov ecx, dword ptr [rdx + 0x110]

// ============================================================================
// Pure Domain Helpers (Unit-Testable Without Running Game)
// ============================================================================

/// Resolved Wwise movement sound parameters derived from a `SoundProfile`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoundOverrideParams {
    pub hero_id: u8,
    pub hero_skin: u8,
    pub shoes: u16,
    pub tops: Option<u16>,
    pub bottoms: Option<u16>,
}

impl SoundOverrideParams {
    /// Maps a `SoundProfile` to concrete Wwise DialogueEvent arguments.
    ///
    /// Returns `None` for `SoundProfile::Inherit`, leaving vanilla game audio untouched.
    pub const fn from_profile(profile: SoundProfile) -> Option<Self> {
        match profile {
            SoundProfile::Inherit => None,
            SoundProfile::DuchessDarknessHeels => Some(Self {
                hero_id: HERO_ID_DUCHESS,
                hero_skin: HERO_SKIN_DARKNESS,
                shoes: MATERIAL_LEATHER_BOOTS,
                tops: Some(MATERIAL_LEATHER_BOOTS),
                bottoms: Some(MATERIAL_LEATHER_BOOTS),
            }),
            SoundProfile::LightCloth => Some(Self {
                hero_id: HERO_ID_DUCHESS,
                hero_skin: HERO_SKIN_DEFAULT,
                shoes: MATERIAL_LEATHER_BOOTS,
                tops: Some(MATERIAL_CLOTH),
                bottoms: Some(MATERIAL_CLOTH),
            }),
            SoundProfile::LeatherBoots => Some(Self {
                hero_id: HERO_ID_WILDCARD,
                hero_skin: HERO_SKIN_DEFAULT,
                shoes: MATERIAL_LEATHER_BOOTS,
                tops: Some(MATERIAL_LEATHER_BOOTS),
                bottoms: Some(MATERIAL_LEATHER_BOOTS),
            }),
            SoundProfile::HeavyArmor => Some(Self {
                hero_id: HERO_ID_WILDCARD,
                hero_skin: HERO_SKIN_DEFAULT,
                shoes: MATERIAL_HEAVY_IRON,
                tops: Some(MATERIAL_HEAVY_IRON),
                bottoms: Some(MATERIAL_HEAVY_IRON),
            }),
            SoundProfile::Barefoot => Some(Self {
                hero_id: HERO_ID_WILDCARD,
                hero_skin: HERO_SKIN_DEFAULT,
                shoes: MATERIAL_FLESH_BARE,
                tops: Some(MATERIAL_CLOTH),
                bottoms: Some(MATERIAL_CLOTH),
            }),
            SoundProfile::Custom {
                hero_id,
                hero_skin,
                shoes,
                tops,
                bottoms,
            } => Some(Self {
                hero_id,
                hero_skin,
                shoes,
                tops,
                bottoms,
            }),
        }
    }
}

/// Resolves the blood VFX variation value (`0=Red`, `1=White`, `2=Blue`) for `feel`,
/// or `None` when `blood_vfx == BloodVfx::Inherit`.
pub const fn resolve_blood_variation(feel: SkinFeelConfig) -> Option<u32> {
    match feel.blood_vfx.variation_value() {
        Some(v) => Some(v as u32),
        None => None,
    }
}

/// Applies secondary hit-material suppression for `CSPlayerMaterialModule::GetDefenseMaterialSfx`.
///
/// When `feel.suppress_ceramics` is enabled and the engine queries slot 2 (`edx == 1`,
/// `defenseMaterialSfx2`) returning `_180_Ceramics`, replaces it with `_139_None` (`139`).
pub const fn resolve_defense_material_sfx_override(
    feel: SkinFeelConfig,
    slot: u32,
    original_material: u32,
) -> u32 {
    if feel.suppress_ceramics
        && slot == DEFENSE_MATERIAL_SFX_SLOT_2
        && original_material == DEFENSE_MATERIAL_CERAMICS
    {
        DEFENSE_MATERIAL_NONE
    } else {
        original_material
    }
}

/// Resolves the footprint decal base ID override for slot `slot_idx`.
///
/// Only slot `0` (`autoFootEffectDecalBaseId1`, `EPP + 0x110`) is overridden so secondary
/// slots (`1`/`2`, normally `-1`) are preserved cleanly.
pub const fn resolve_footprint_decal_override(feel: SkinFeelConfig, slot_idx: u32) -> Option<i32> {
    if slot_idx == 0 {
        feel.footprint_decal.decal_base_id()
    } else {
        None
    }
}

// ============================================================================
// Thread-Local RAII Sound Scope Guard (Gameplay Movement Sound Isolation)
// ============================================================================

thread_local! {
    static TLS_SOUND_OVERRIDE: Cell<Option<SoundOverrideParams>> = const { Cell::new(None) };
}

/// RAII scope guard activating a `SoundOverrideParams` for the duration of a single
/// MainPlayer `EmitChrMovementSound` call; unconditionally restores previous TLS on drop or unwind.
pub(crate) struct TlsSoundGuard {
    previous: Option<SoundOverrideParams>,
}

impl TlsSoundGuard {
    pub(crate) fn enter(params: Option<SoundOverrideParams>) -> Self {
        let previous = TLS_SOUND_OVERRIDE.with(|cell| cell.replace(params));
        Self { previous }
    }
}

impl Drop for TlsSoundGuard {
    fn drop(&mut self) {
        TLS_SOUND_OVERRIDE.with(|cell| cell.set(self.previous));
    }
}

#[inline]
fn current_tls_sound_override() -> Option<SoundOverrideParams> {
    TLS_SOUND_OVERRIDE.with(Cell::get)
}

// ============================================================================
// Engine Struct Layouts, Function Types & Trampolines
// ============================================================================

/// Output buffer populated by `0x00443840` (`GetPlayerFootDecalInfo`).
#[repr(C)]
struct FootDecalInfo {
    param_mod: u32,    // +0x00
    decal_base_1: i32, // +0x04 (`autoFootEffectDecalBaseId1`, EPP + 0x110)
    decal_base_2: i32, // +0x08 (`autoFootEffectDecalBaseId2`, EPP + 0xDE)
    decal_base_3: i32, // +0x0C (`autoFootEffectDecalBaseId3`, EPP + 0xE0)
    flags: u32,        // +0x10 (`0xFFFF0000`)
}

type EmitChrMovementSoundFn = unsafe extern "system" fn(
    out_handle: *mut c_void,
    chr_ins: *mut u8,
    sound_id: *const c_void,
    dmy_poly: *const c_void,
    is_local_flag: u8,
) -> *mut c_void;

type FootstepArgsBuilderFn = unsafe extern "system" fn(
    out_vec: *mut c_void,
    hero_id: u8,
    hero_skin: u8,
    shoes: u16,
    def_mat: u32,
);

type ArmorFoleyArgsBuilderFn = unsafe extern "system" fn(
    out_vec: *mut c_void,
    hero_id: u8,
    hero_skin: u8,
    tops: u32,
    bottoms: u32,
    def_mat: u32,
);

type UpdateRemoEquipSoundFn = unsafe extern "system" fn(remo_se_act: *mut u8);

type GetDefenseMaterialVariationFn = unsafe extern "system" fn(material_module: *const u8) -> u32;

type GetDefenseMaterialSfxFn =
    unsafe extern "system" fn(material_module: *const u8, slot: u32) -> u32;

type GetPlayerFootDecalInfoFn =
    unsafe extern "system" fn(out_info: *mut FootDecalInfo, player_ins: *mut u8) -> *mut FootDecalInfo;

type GetChrFootDecalIdFn =
    unsafe extern "system" fn(out_decal_id: *mut i32, chr_ins: *mut u8, slot_idx: u32) -> *mut i32;

static FEEL_HOOKS_INSTALLED: AtomicBool = AtomicBool::new(false);

static ORIG_EMIT_CHR_MOVEMENT_SOUND: AtomicUsize = AtomicUsize::new(0);
static ORIG_FOOTSTEP_ARGS_BUILDER: AtomicUsize = AtomicUsize::new(0);
static ORIG_ARMOR_FOLEY_ARGS_BUILDER: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE_REMO_EQUIP_SOUND: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_DEFENSE_MATERIAL_VARIATION: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_DEFENSE_MATERIAL_SFX: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_PLAYER_FOOT_DECAL_INFO: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_CHR_FOOT_DECAL_ID: AtomicUsize = AtomicUsize::new(0);

// ============================================================================
// Detour Implementations (Strict Local MainPlayer Isolation)
// ============================================================================

unsafe extern "system" fn detour_emit_chr_movement_sound(
    out_handle: *mut c_void,
    chr_ins: *mut u8,
    sound_id: *const c_void,
    dmy_poly: *const c_void,
    is_local_flag: u8,
) -> *mut c_void {
    let orig_addr = ORIG_EMIT_CHR_MOVEMENT_SOUND.load(Ordering::Acquire);
    if orig_addr == 0 {
        return out_handle;
    }
    let orig: EmitChrMovementSoundFn = std::mem::transmute(orig_addr);

    let sound_params = if crate::hooks::parts::is_main_player(chr_ins) {
        crate::hooks::parts::active_override_for_main_player()
            .and_then(|ov| SoundOverrideParams::from_profile(ov.feel.sound_profile))
    } else {
        None
    };

    let _guard = TlsSoundGuard::enter(sound_params);
    orig(out_handle, chr_ins, sound_id, dmy_poly, is_local_flag)
}

unsafe extern "system" fn detour_footstep_args_builder(
    out_vec: *mut c_void,
    hero_id: u8,
    hero_skin: u8,
    shoes: u16,
    def_mat: u32,
) {
    let orig_addr = ORIG_FOOTSTEP_ARGS_BUILDER.load(Ordering::Acquire);
    if orig_addr == 0 {
        return;
    }
    let orig: FootstepArgsBuilderFn = std::mem::transmute(orig_addr);

    if let Some(params) = current_tls_sound_override() {
        orig(out_vec, params.hero_id, params.hero_skin, params.shoes, def_mat);
    } else {
        orig(out_vec, hero_id, hero_skin, shoes, def_mat);
    }
}

unsafe extern "system" fn detour_armor_foley_args_builder(
    out_vec: *mut c_void,
    hero_id: u8,
    hero_skin: u8,
    tops: u32,
    bottoms: u32,
    def_mat: u32,
) {
    let orig_addr = ORIG_ARMOR_FOLEY_ARGS_BUILDER.load(Ordering::Acquire);
    if orig_addr == 0 {
        return;
    }
    let orig: ArmorFoleyArgsBuilderFn = std::mem::transmute(orig_addr);

    if let Some(params) = current_tls_sound_override() {
        let effective_tops = params.tops.map(u32::from).unwrap_or(tops);
        let effective_bottoms = params.bottoms.map(u32::from).unwrap_or(bottoms);
        orig(
            out_vec,
            params.hero_id,
            params.hero_skin,
            effective_tops,
            effective_bottoms,
            def_mat,
        );
    } else {
        orig(out_vec, hero_id, hero_skin, tops, bottoms, def_mat);
    }
}

unsafe extern "system" fn detour_update_remo_equip_sound(remo_se_act: *mut u8) {
    let orig_addr = ORIG_UPDATE_REMO_EQUIP_SOUND.load(Ordering::Acquire);
    if orig_addr == 0 {
        return;
    }
    let orig: UpdateRemoEquipSoundFn = std::mem::transmute(orig_addr);
    orig(remo_se_act);

    if remo_se_act.is_null() {
        return;
    }
    // Only override cutscene SE when `IsForceRefLocalPlayerEquipData` (`+0x301`) is set.
    if *remo_se_act.add(REMO_SE_IS_LOCAL_PLAYER_OFFSET) == 0 {
        return;
    }
    let Some(ov) = crate::hooks::parts::active_override_for_main_player() else {
        return;
    };
    let Some(params) = SoundOverrideParams::from_profile(ov.feel.sound_profile) else {
        return;
    };

    if let Some(tops) = params.tops {
        *(remo_se_act.add(REMO_SE_TOPS_OFFSET) as *mut u16) = tops;
    }
    if let Some(bottoms) = params.bottoms {
        *(remo_se_act.add(REMO_SE_BOTTOMS_OFFSET) as *mut u16) = bottoms;
    }
    *(remo_se_act.add(REMO_SE_PLAYER_SHOES_OFFSET) as *mut u16) = params.shoes;
    *remo_se_act.add(REMO_SE_HERO_ID_OFFSET) = params.hero_id;
    *remo_se_act.add(REMO_SE_HERO_SKIN_OFFSET) = params.hero_skin;
}

unsafe extern "system" fn detour_get_defense_material_variation(material_module: *const u8) -> u32 {
    if !material_module.is_null() {
        let owner_chr = *(material_module.add(MATERIAL_MODULE_OWNER_OFFSET) as *const *const u8);
        if crate::hooks::parts::is_main_player(owner_chr) {
            if let Some(ov) = crate::hooks::parts::active_override_for_main_player() {
                if let Some(variation) = resolve_blood_variation(ov.feel) {
                    return variation;
                }
            }
        }
    }

    let orig_addr = ORIG_GET_DEFENSE_MATERIAL_VARIATION.load(Ordering::Acquire);
    if orig_addr != 0 {
        let orig: GetDefenseMaterialVariationFn = std::mem::transmute(orig_addr);
        orig(material_module)
    } else {
        0
    }
}

unsafe extern "system" fn detour_get_defense_material_sfx(
    material_module: *const u8,
    slot: u32,
) -> u32 {
    let orig_addr = ORIG_GET_DEFENSE_MATERIAL_SFX.load(Ordering::Acquire);
    let orig_val = if orig_addr != 0 {
        let orig: GetDefenseMaterialSfxFn = std::mem::transmute(orig_addr);
        orig(material_module, slot)
    } else {
        DEFENSE_MATERIAL_NONE
    };

    if !material_module.is_null() && slot == DEFENSE_MATERIAL_SFX_SLOT_2 {
        let owner_chr = *(material_module.add(MATERIAL_MODULE_OWNER_OFFSET) as *const *const u8);
        if crate::hooks::parts::is_main_player(owner_chr) {
            if let Some(ov) = crate::hooks::parts::active_override_for_main_player() {
                return resolve_defense_material_sfx_override(ov.feel, slot, orig_val);
            }
        }
    }

    orig_val
}

unsafe extern "system" fn detour_get_player_foot_decal_info(
    out_info: *mut FootDecalInfo,
    player_ins: *mut u8,
) -> *mut FootDecalInfo {
    let orig_addr = ORIG_GET_PLAYER_FOOT_DECAL_INFO.load(Ordering::Acquire);
    if orig_addr == 0 {
        return out_info;
    }
    let orig: GetPlayerFootDecalInfoFn = std::mem::transmute(orig_addr);
    let res = orig(out_info, player_ins);

    if !out_info.is_null() && crate::hooks::parts::is_main_player(player_ins) {
        if let Some(ov) = crate::hooks::parts::active_override_for_main_player() {
            if let Some(decal_id) = resolve_footprint_decal_override(ov.feel, 0) {
                (*out_info).decal_base_1 = decal_id;
            }
        }
    }

    res
}

unsafe extern "system" fn detour_get_chr_foot_decal_id(
    out_decal_id: *mut i32,
    chr_ins: *mut u8,
    slot_idx: u32,
) -> *mut i32 {
    let orig_addr = ORIG_GET_CHR_FOOT_DECAL_ID.load(Ordering::Acquire);
    if orig_addr == 0 {
        return out_decal_id;
    }
    let orig: GetChrFootDecalIdFn = std::mem::transmute(orig_addr);
    let res = orig(out_decal_id, chr_ins, slot_idx);

    if !out_decal_id.is_null() && slot_idx == 0 && crate::hooks::parts::is_main_player(chr_ins) {
        if let Some(ov) = crate::hooks::parts::active_override_for_main_player() {
            if let Some(decal_id) = resolve_footprint_decal_override(ov.feel, slot_idx) {
                *out_decal_id = decal_id;
            }
        }
    }

    res
}

// ============================================================================
// Pure AOB + Semantic Cross-Verification Resolver
// ============================================================================

/// Resolved RVA targets for all independent feel hooks.
///
/// Each field resolves independently so a missing signature on a future game patch degrades
/// only that specific feel hook without blocking the others or core model hot-swap.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResolvedFeelHooks {
    pub emit_chr_movement_sound_rva: Option<usize>,
    pub footstep_args_builder_rva: Option<usize>,
    pub armor_foley_args_builder_rva: Option<usize>,
    pub update_remo_equip_sound_rva: Option<usize>,
    pub get_defense_material_variation_rva: Option<usize>,
    pub get_defense_material_sfx_rva: Option<usize>,
    pub get_player_foot_decal_info_rva: Option<usize>,
    pub get_chr_foot_decal_id_rva: Option<usize>,
}

fn scan_all_hits_across_sections(sections: &[(usize, &[u8])], pattern: &str) -> Vec<(usize, usize)> {
    let mut hits = Vec::new();
    for (sec_idx, &(sec_rva, slice)) in sections.iter().enumerate() {
        for off in scan_aob(slice, pattern) {
            hits.push((sec_idx, sec_rva + off));
        }
    }
    hits
}

fn scan_unique_rva_across_sections(sections: &[(usize, &[u8])], pattern: &str) -> Option<usize> {
    let hits = scan_all_hits_across_sections(sections, pattern);
    if hits.len() == 1 {
        Some(hits[0].1)
    } else {
        None
    }
}

fn slice_at_rva<'a>(sections: &'a [(usize, &'a [u8])], rva: usize, max_len: usize) -> Option<&'a [u8]> {
    for &(sec_rva, slice) in sections {
        if rva >= sec_rva && rva < sec_rva + slice.len() {
            let rel = rva - sec_rva;
            let end = (rel + max_len).min(slice.len());
            return Some(&slice[rel..end]);
        }
    }
    None
}

fn resolve_rel32_jmp(code: &[u8], jmp_offset: usize) -> Option<usize> {
    let end = jmp_offset.checked_add(5)?;
    if end > code.len() || code[jmp_offset] != 0xE9 {
        return None;
    }
    resolve_rip_rel32(code, jmp_offset + 1, end)
}

/// Checks whether a `ChrAsm` getter at `callee_rva` reads the BD protector slot (`[rcx+0xE0]`)
/// and calls a helper containing `leaf_insn_pattern` within its first `leaf_window` bytes.
fn verify_chr_asm_bd_getter_chain(
    sections: &[(usize, &[u8])],
    callee_rva: usize,
    leaf_insn_pattern: &str,
    leaf_window: usize,
) -> bool {
    let Some(callee_body) = slice_at_rva(sections, callee_rva, 0x80) else {
        return false;
    };
    if scan_aob(callee_body, INSN_READ_CHR_ASM_BD_ID).is_empty() {
        return false;
    }

    // Locate the section containing `callee_rva` so signed backward/forward E8 calls resolve properly.
    let Some(&(sec_rva, sec_slice)) = sections
        .iter()
        .find(|&&(rva, s)| callee_rva >= rva && callee_rva < rva + s.len())
    else {
        return false;
    };
    let callee_rel = callee_rva - sec_rva;
    let scan_end = (callee_rel + 0x78).min(sec_slice.len());

    let mut pos = callee_rel;
    while pos + 5 <= scan_end {
        if sec_slice[pos] == 0xE8 {
            if let Some(target_rel) = resolve_rel32_call(sec_slice, pos) {
                let target_rva = sec_rva + target_rel;
                if let Some(leaf_body) = slice_at_rva(sections, target_rva, leaf_window) {
                    if !scan_aob(leaf_body, leaf_insn_pattern).is_empty() {
                        return true;
                    }
                }
            }
        }
        pos += 1;
    }
    false
}

/// Resolves the `EquipParamProtector::GetAutoFootEffectDecalBaseId` target called inside `func_rva`
/// by scanning `E8` calls within `scan_window` and matching the callee reading `[rdx+0x110]`.
fn find_foot_decal_getter_callee(
    sections: &[(usize, &[u8])],
    func_rva: usize,
    scan_window: usize,
) -> Option<usize> {
    let &(sec_rva, sec_slice) = sections
        .iter()
        .find(|&&(rva, s)| func_rva >= rva && func_rva < rva + s.len())?;
    let func_rel = func_rva - sec_rva;
    let scan_end = (func_rel + scan_window).min(sec_slice.len());

    let mut found: Option<usize> = None;
    let mut pos = func_rel;
    while pos + 5 <= scan_end {
        if sec_slice[pos] == 0xE8 {
            if let Some(target_rel) = resolve_rel32_call(sec_slice, pos) {
                let target_rva = sec_rva + target_rel;
                if let Some(callee_body) = slice_at_rva(sections, target_rva, 0x48) {
                    if !scan_aob(callee_body, INSN_READ_FOOT_DECAL_BASE1).is_empty() {
                        match found {
                            None => found = Some(target_rva),
                            Some(prev) if prev == target_rva => {}
                            Some(_) => return None,
                        }
                    }
                }
            }
        }
        pos += 1;
    }
    found
}

/// Resolves and semantically cross-verifies all feel-hook RVAs across executable `.text` sections.
pub(crate) fn resolve_feel_hooks_across_sections(sections: &[(usize, &[u8])]) -> ResolvedFeelHooks {
    let emit_chr_movement_sound_rva =
        scan_unique_rva_across_sections(sections, AOB_EMIT_CHR_MOVEMENT_SOUND);
    let footstep_args_builder_rva =
        scan_unique_rva_across_sections(sections, AOB_FOOTSTEP_ARGS_BUILDER);
    let armor_foley_args_builder_rva =
        scan_unique_rva_across_sections(sections, AOB_ARMOR_FOLEY_ARGS_BUILDER);
    let update_remo_equip_sound_rva =
        scan_unique_rva_across_sections(sections, AOB_UPDATE_REMO_EQUIP_SOUND);

    // Disambiguate `CSPlayerMaterialModule::GetDefenseMaterialVariation` (`0x0045ABF0`) from its
    // identical-shape sibling thunks by verifying tail-jump -> BD slot -> `[rax+0xE2]`.
    let mut var_matches = Vec::new();
    for (sec_idx, thunk_rva) in
        scan_all_hits_across_sections(sections, AOB_MATERIAL_MODULE_0ARG_THUNK)
    {
        let (sec_rva, sec_slice) = sections[sec_idx];
        let rel = thunk_rva - sec_rva;
        if let Some(callee_rel) = resolve_rel32_jmp(sec_slice, rel + MATERIAL_MODULE_0ARG_JMP_OFFSET)
        {
            let callee_rva = sec_rva + callee_rel;
            if verify_chr_asm_bd_getter_chain(sections, callee_rva, INSN_READ_DEF_MAT_VARIATION, 0x20)
            {
                var_matches.push(thunk_rva);
            }
        }
    }
    let get_defense_material_variation_rva = if var_matches.len() == 1 {
        Some(var_matches[0])
    } else {
        None
    };

    // Resolve & semantically cross-verify `CSPlayerMaterialModule::GetDefenseMaterialSfx` (`0x0045ABC0`).
    let mut sfx_matches = Vec::new();
    for (sec_idx, thunk_rva) in
        scan_all_hits_across_sections(sections, AOB_GET_DEFENSE_MATERIAL_SFX)
    {
        let (sec_rva, sec_slice) = sections[sec_idx];
        let rel = thunk_rva - sec_rva;
        if let Some(callee_rel) = resolve_rel32_jmp(sec_slice, rel + DEFENSE_MATERIAL_SFX_JMP_OFFSET)
        {
            let callee_rva = sec_rva + callee_rel;
            if verify_chr_asm_bd_getter_chain(sections, callee_rva, INSN_READ_DEF_MAT_SFX2, 0x38) {
                sfx_matches.push(thunk_rva);
            }
        }
    }
    let get_defense_material_sfx_rva = if sfx_matches.len() == 1 {
        Some(sfx_matches[0])
    } else {
        None
    };

    // Resolve & cross-verify both TAE footprint decal callers against `GetAutoFootEffectDecalBaseId`.
    let get_player_foot_decal_info_rva =
        scan_unique_rva_across_sections(sections, AOB_GET_PLAYER_FOOT_DECAL_INFO)
            .filter(|&rva| find_foot_decal_getter_callee(sections, rva, 0x100).is_some());

    let get_chr_foot_decal_id_rva =
        scan_unique_rva_across_sections(sections, AOB_GET_CHR_FOOT_DECAL_ID)
            .filter(|&rva| find_foot_decal_getter_callee(sections, rva, 0xD0).is_some());

    ResolvedFeelHooks {
        emit_chr_movement_sound_rva,
        footstep_args_builder_rva,
        armor_foley_args_builder_rva,
        update_remo_equip_sound_rva,
        get_defense_material_variation_rva,
        get_defense_material_sfx_rva,
        get_player_foot_decal_info_rva,
        get_chr_foot_decal_id_rva,
    }
}

// ============================================================================
// Non-Fatal MinHook Installation
// ============================================================================

/// Installs a cohesive group of hooks atomically. On failure, cleans up only this group and
/// returns an empty `Vec` so sibling hooks and core model hot-swap remain unaffected.
unsafe fn install_hook_group(
    group_name: &'static str,
    specs: &[(&'static str, usize, *mut c_void, &AtomicUsize)],
) -> Vec<usize> {
    let mut created = Vec::with_capacity(specs.len());

    for &(name, target_addr, detour_ptr, slot) in specs {
        match MinHook::create_hook(target_addr as *mut c_void, detour_ptr) {
            Ok(trampoline) => {
                slot.store(trampoline as usize, Ordering::Release);
                created.push(target_addr);
            }
            Err(status) => {
                log::warn!(
                    "FeelHooks[{}]: MinHook::create_hook failed for '{}': {}; skipping group",
                    group_name,
                    name,
                    status
                );
                for &prev in created.iter().rev() {
                    let _ = MinHook::remove_hook(prev as *mut c_void);
                }
                for &(_, _, _, s) in specs {
                    s.store(0, Ordering::Release);
                }
                return Vec::new();
            }
        }
    }

    for &(name, target_addr, _, _) in specs {
        if let Err(status) = MinHook::queue_enable_hook(target_addr as *mut c_void) {
            log::warn!(
                "FeelHooks[{}]: MinHook::queue_enable_hook failed for '{}': {}; skipping group",
                group_name,
                name,
                status
            );
            for &prev in created.iter().rev() {
                let _ = MinHook::remove_hook(prev as *mut c_void);
            }
            for &(_, _, _, s) in specs {
                s.store(0, Ordering::Release);
            }
            return Vec::new();
        }
    }

    if let Err(status) = MinHook::apply_queued() {
        log::warn!(
            "FeelHooks[{}]: MinHook::apply_queued failed: {}; skipping group",
            group_name,
            status
        );
        for &prev in created.iter().rev() {
            let _ = MinHook::disable_hook(prev as *mut c_void);
            let _ = MinHook::remove_hook(prev as *mut c_void);
        }
        for &(_, _, _, s) in specs {
            s.store(0, Ordering::Release);
        }
        return Vec::new();
    }

    created
}

/// Scans `module_base` and installs all independent character-feel detours (footsteps + cloth foley,
/// hit blood VFX color + ceramics spark suppression, and footprint decals).
///
/// Strictly non-fatal: any AOB mismatch or MinHook error logs a warning and skips only that
/// optional feel hook, returning the list of successfully enabled hook targets for `EngineHookGuard`.
pub(crate) unsafe fn install_feel_hooks(module_base: *const u8) -> Vec<usize> {
    if FEEL_HOOKS_INSTALLED.swap(true, Ordering::AcqRel) {
        return Vec::new();
    }

    let Some(sections) = enumerate_pe_text_sections(module_base) else {
        log::warn!("FeelHooks: failed to parse PE .text sections; skipping optional feel hooks");
        return Vec::new();
    };

    let section_slices: Vec<(usize, &[u8])> = sections
        .iter()
        .map(|sec| {
            let slice = std::slice::from_raw_parts(module_base.add(sec.rva), sec.virtual_size);
            (sec.rva, slice)
        })
        .collect();

    let resolved = resolve_feel_hooks_across_sections(&section_slices);
    let base_addr = module_base as usize;
    let mut enabled_targets = Vec::new();

    // 1. Gameplay Footsteps + Cloth/Armor Foley (scope gate + Wwise argument builders).
    match resolved.emit_chr_movement_sound_rva {
        Some(emit_rva) => {
            let mut sound_specs: Vec<(&'static str, usize, *mut c_void, &AtomicUsize)> = vec![(
                "EmitChrMovementSound",
                base_addr + emit_rva,
                detour_emit_chr_movement_sound as *mut c_void,
                &ORIG_EMIT_CHR_MOVEMENT_SOUND,
            )];
            if let Some(rva) = resolved.footstep_args_builder_rva {
                sound_specs.push((
                    "Footstep_ArgsBuilder",
                    base_addr + rva,
                    detour_footstep_args_builder as *mut c_void,
                    &ORIG_FOOTSTEP_ARGS_BUILDER,
                ));
            } else {
                log::warn!("FeelHooks: Footstep_ArgsBuilder AOB did not match uniquely; skipping");
            }
            if let Some(rva) = resolved.armor_foley_args_builder_rva {
                sound_specs.push((
                    "ArmorFoley_ArgsBuilder",
                    base_addr + rva,
                    detour_armor_foley_args_builder as *mut c_void,
                    &ORIG_ARMOR_FOLEY_ARGS_BUILDER,
                ));
            } else {
                log::warn!("FeelHooks: ArmorFoley_ArgsBuilder AOB did not match uniquely; skipping");
            }

            if sound_specs.len() > 1 {
                let installed = install_hook_group("gameplay_sound", &sound_specs);
                if !installed.is_empty() {
                    log::info!(
                        "FeelHooks: gameplay movement sound active (Emit=+0x{:X}, Footstep={:?}, Foley={:?})",
                        emit_rva,
                        resolved.footstep_args_builder_rva.map(|r| format!("+0x{r:X}")),
                        resolved.armor_foley_args_builder_rva.map(|r| format!("+0x{r:X}"))
                    );
                    enabled_targets.extend(installed);
                }
            }
        }
        None => {
            log::warn!(
                "FeelHooks: EmitChrMovementSound AOB did not match uniquely; skipping gameplay sound hooks"
            );
        }
    }

    // 2. Cutscene (`CSRemoSeAct`) equip sound parameter override.
    if let Some(remo_rva) = resolved.update_remo_equip_sound_rva {
        let installed = install_hook_group(
            "remo_sound",
            &[(
                "CSRemoSeAct::UpdatePlayerEquipSoundParams",
                base_addr + remo_rva,
                detour_update_remo_equip_sound as *mut c_void,
                &ORIG_UPDATE_REMO_EQUIP_SOUND,
            )],
        );
        if !installed.is_empty() {
            log::info!(
                "FeelHooks: cutscene equip sound active (UpdatePlayerEquipSoundParams=+0x{:X})",
                remo_rva
            );
            enabled_targets.extend(installed);
        }
    } else {
        log::warn!(
            "FeelHooks: CSRemoSeAct::UpdatePlayerEquipSoundParams AOB did not match uniquely; skipping"
        );
    }

    // 3. Hit Blood Splash VFX Color (`CSPlayerMaterialModule::GetDefenseMaterialVariation`).
    if let Some(var_rva) = resolved.get_defense_material_variation_rva {
        let installed = install_hook_group(
            "blood_vfx",
            &[(
                "CSPlayerMaterialModule::GetDefenseMaterialVariation",
                base_addr + var_rva,
                detour_get_defense_material_variation as *mut c_void,
                &ORIG_GET_DEFENSE_MATERIAL_VARIATION,
            )],
        );
        if !installed.is_empty() {
            log::info!(
                "FeelHooks: blood VFX color override active (GetDefenseMaterialVariation=+0x{:X})",
                var_rva
            );
            enabled_targets.extend(installed);
        }
    } else {
        log::warn!(
            "FeelHooks: GetDefenseMaterialVariation AOB/semantic match failed; skipping blood VFX hook"
        );
    }

    // 4. Secondary Hit Material Ceramics Suppression (`CSPlayerMaterialModule::GetDefenseMaterialSfx`).
    if let Some(sfx_rva) = resolved.get_defense_material_sfx_rva {
        let installed = install_hook_group(
            "ceramics_suppress",
            &[(
                "CSPlayerMaterialModule::GetDefenseMaterialSfx",
                base_addr + sfx_rva,
                detour_get_defense_material_sfx as *mut c_void,
                &ORIG_GET_DEFENSE_MATERIAL_SFX,
            )],
        );
        if !installed.is_empty() {
            log::info!(
                "FeelHooks: ceramics spark suppression active (GetDefenseMaterialSfx=+0x{:X})",
                sfx_rva
            );
            enabled_targets.extend(installed);
        }
    } else {
        log::warn!(
            "FeelHooks: GetDefenseMaterialSfx AOB/semantic match failed; skipping ceramics hook"
        );
    }

    // 5. Footprint Decals (both TAE auto foot-effect and explicit foot-decal builders).
    if let Some(info_rva) = resolved.get_player_foot_decal_info_rva {
        let installed = install_hook_group(
            "foot_decal_info",
            &[(
                "GetPlayerFootDecalInfo",
                base_addr + info_rva,
                detour_get_player_foot_decal_info as *mut c_void,
                &ORIG_GET_PLAYER_FOOT_DECAL_INFO,
            )],
        );
        if !installed.is_empty() {
            log::info!(
                "FeelHooks: footprint auto-effect decal override active (GetPlayerFootDecalInfo=+0x{:X})",
                info_rva
            );
            enabled_targets.extend(installed);
        }
    } else {
        log::warn!(
            "FeelHooks: GetPlayerFootDecalInfo AOB/semantic match failed; skipping auto foot decal hook"
        );
    }

    if let Some(id_rva) = resolved.get_chr_foot_decal_id_rva {
        let installed = install_hook_group(
            "foot_decal_id",
            &[(
                "GetChrFootDecalId",
                base_addr + id_rva,
                detour_get_chr_foot_decal_id as *mut c_void,
                &ORIG_GET_CHR_FOOT_DECAL_ID,
            )],
        );
        if !installed.is_empty() {
            log::info!(
                "FeelHooks: footprint explicit decal override active (GetChrFootDecalId=+0x{:X})",
                id_rva
            );
            enabled_targets.extend(installed);
        }
    } else {
        log::warn!(
            "FeelHooks: GetChrFootDecalId AOB/semantic match failed; skipping explicit foot decal hook"
        );
    }

    log::info!(
        "FeelHooks: enabled {} optional character-feel detours",
        enabled_targets.len()
    );
    enabled_targets
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::{BloodVfx, FootprintDecal};

    #[test]
    fn test_sound_profile_mapping_all_presets_and_custom() {
        assert_eq!(SoundOverrideParams::from_profile(SoundProfile::Inherit), None);

        assert_eq!(
            SoundOverrideParams::from_profile(SoundProfile::DuchessDarknessHeels),
            Some(SoundOverrideParams {
                hero_id: 4,
                hero_skin: 20,
                shoes: 108,
                tops: Some(108),
                bottoms: Some(108),
            })
        );

        assert_eq!(
            SoundOverrideParams::from_profile(SoundProfile::LightCloth),
            Some(SoundOverrideParams {
                hero_id: 4,
                hero_skin: 0,
                shoes: 108,
                tops: Some(113),
                bottoms: Some(113),
            })
        );

        assert_eq!(
            SoundOverrideParams::from_profile(SoundProfile::LeatherBoots),
            Some(SoundOverrideParams {
                hero_id: 0,
                hero_skin: 0,
                shoes: 108,
                tops: Some(108),
                bottoms: Some(108),
            })
        );

        assert_eq!(
            SoundOverrideParams::from_profile(SoundProfile::HeavyArmor),
            Some(SoundOverrideParams {
                hero_id: 0,
                hero_skin: 0,
                shoes: 112,
                tops: Some(112),
                bottoms: Some(112),
            })
        );

        assert_eq!(
            SoundOverrideParams::from_profile(SoundProfile::Barefoot),
            Some(SoundOverrideParams {
                hero_id: 0,
                hero_skin: 0,
                shoes: 109,
                tops: Some(113),
                bottoms: Some(113),
            })
        );

        let custom = SoundProfile::Custom {
            hero_id: 10,
            hero_skin: 60,
            shoes: 108,
            tops: Some(113),
            bottoms: None,
        };
        assert_eq!(
            SoundOverrideParams::from_profile(custom),
            Some(SoundOverrideParams {
                hero_id: 10,
                hero_skin: 60,
                shoes: 108,
                tops: Some(113),
                bottoms: None,
            })
        );
    }

    #[test]
    fn test_blood_vfx_and_ceramics_suppression_logic() {
        let mut feel = SkinFeelConfig::default();
        assert_eq!(resolve_blood_variation(feel), None);
        assert_eq!(resolve_defense_material_sfx_override(feel, 1, 180), 180);

        feel.blood_vfx = BloodVfx::Red;
        assert_eq!(resolve_blood_variation(feel), Some(0));
        feel.blood_vfx = BloodVfx::White;
        assert_eq!(resolve_blood_variation(feel), Some(1));
        feel.blood_vfx = BloodVfx::Blue;
        assert_eq!(resolve_blood_variation(feel), Some(2));

        // Ceramics suppression applies ONLY to slot 2 (edx == 1) when original == 180.
        feel.suppress_ceramics = true;
        assert_eq!(resolve_defense_material_sfx_override(feel, 1, 180), 139);
        // Primary flesh slot (edx == 0) is never suppressed.
        assert_eq!(resolve_defense_material_sfx_override(feel, 0, 109), 109);
        assert_eq!(resolve_defense_material_sfx_override(feel, 0, 180), 180);
        // Non-ceramic secondary armor sparks (e.g. Iron 106 / HeavyIron 112 / None 139) remain intact.
        assert_eq!(resolve_defense_material_sfx_override(feel, 1, 106), 106);
        assert_eq!(resolve_defense_material_sfx_override(feel, 1, 112), 112);
        assert_eq!(resolve_defense_material_sfx_override(feel, 1, 139), 139);
    }

    #[test]
    fn test_footprint_decal_mapping_and_slot_gating() {
        let mut feel = SkinFeelConfig::default();
        assert_eq!(resolve_footprint_decal_override(feel, 0), None);
        assert_eq!(resolve_footprint_decal_override(feel, 1), None);

        let cases = [
            (FootprintDecal::FeminineBoot, 110),
            (FootprintDecal::Boot, 111),
            (FootprintDecal::HeavyBoot, 112),
            (FootprintDecal::Talons, 161),
            (FootprintDecal::Barefoot, 100),
            (FootprintDecal::Custom(250), 250),
        ];
        for (decal, expected_id) in cases {
            feel.footprint_decal = decal;
            assert_eq!(resolve_footprint_decal_override(feel, 0), Some(expected_id));
            // Secondary slots 1 and 2 must remain untouched.
            assert_eq!(resolve_footprint_decal_override(feel, 1), None);
            assert_eq!(resolve_footprint_decal_override(feel, 2), None);
        }
    }

    #[test]
    fn test_tls_sound_guard_restores_on_drop_and_panic() {
        assert_eq!(current_tls_sound_override(), None);

        let params = SoundOverrideParams::from_profile(SoundProfile::DuchessDarknessHeels).unwrap();
        {
            let _guard = TlsSoundGuard::enter(Some(params));
            assert_eq!(current_tls_sound_override(), Some(params));

            // Nested guard restores outer params on drop.
            let inner_params = SoundOverrideParams::from_profile(SoundProfile::Barefoot).unwrap();
            {
                let _inner = TlsSoundGuard::enter(Some(inner_params));
                assert_eq!(current_tls_sound_override(), Some(inner_params));
            }
            assert_eq!(current_tls_sound_override(), Some(params));
        }
        assert_eq!(current_tls_sound_override(), None);

        // Unwind safety: panic inside guarded scope must still restore TLS to None.
        let panicked = std::panic::catch_unwind(|| {
            let _guard = TlsSoundGuard::enter(Some(params));
            assert_eq!(current_tls_sound_override(), Some(params));
            panic!("simulated detour unwind");
        });
        assert!(panicked.is_err());
        assert_eq!(current_tls_sound_override(), None);
    }

    #[test]
    fn test_all_feel_aob_patterns_parse_and_degrade_cleanly_on_empty_buffer() {
        let empty: &[u8] = &[];
        let patterns = [
            AOB_EMIT_CHR_MOVEMENT_SOUND,
            AOB_FOOTSTEP_ARGS_BUILDER,
            AOB_ARMOR_FOLEY_ARGS_BUILDER,
            AOB_UPDATE_REMO_EQUIP_SOUND,
            AOB_MATERIAL_MODULE_0ARG_THUNK,
            AOB_GET_DEFENSE_MATERIAL_SFX,
            AOB_GET_PLAYER_FOOT_DECAL_INFO,
            AOB_GET_CHR_FOOT_DECAL_ID,
            INSN_READ_CHR_ASM_BD_ID,
            INSN_READ_DEF_MAT_VARIATION,
            INSN_READ_DEF_MAT_SFX2,
            INSN_READ_FOOT_DECAL_BASE1,
        ];
        for pat in patterns {
            // Confirm every token is valid hex or wildcard and matches a synthesized byte stream.
            let synthesized: Vec<u8> = pat
                .split_whitespace()
                .map(|tok| {
                    if tok == "?" || tok == "??" {
                        0x90
                    } else {
                        u8::from_str_radix(tok, 16)
                            .unwrap_or_else(|_| panic!("invalid hex token '{tok}' in AOB"))
                    }
                })
                .collect();
            assert_eq!(scan_aob(&synthesized, pat), vec![0]);
            assert!(scan_aob(empty, pat).is_empty());
        }

        // Empty / mismatched section buffers degrade cleanly with all fields None.
        let resolved = resolve_feel_hooks_across_sections(&[(0x1000, &[0xCC; 0x100])]);
        assert_eq!(resolved, ResolvedFeelHooks::default());
    }

    #[test]
    fn test_synthetic_thunk_disambiguation_selects_only_defense_material_variation() {
        // Synthesize two identical-shape 0-arg thunks (matching retail 0x45ABF0 vs 0x45ADD0)
        // plus their callees and leaf getters, and verify semantic filtering selects ONLY the
        // one that reads `[rcx+0xE0]` and `[rax+0xE2]`.
        let base_rva = 0x1000usize;
        let mut buf = vec![0xCCu8; 0x400];

        let write_rel32 = |buf: &mut [u8], pos: usize, opcode: u8, target: usize| {
            buf[pos] = opcode;
            let rel = (target as isize) - ((pos + 5) as isize);
            buf[pos + 1..pos + 5].copy_from_slice(&(rel as i32).to_le_bytes());
        };

        // Thunk 1 at +0x00 -> tail-jumps to Callee 1 (+0x100) -> calls Leaf 1 (+0x200, reads +0xE2).
        let thunk_template: [u8; 28] = [
            0x48, 0x83, 0xEC, 0x28, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x8B, 0xC8, 0x48, 0x8B,
            0x10, 0xFF, 0x92, 0x48, 0x02, 0x00, 0x00, 0x48, 0x8B, 0xC8, 0x48, 0x83, 0xC4, 0x28,
        ];
        buf[0x00..0x1C].copy_from_slice(&thunk_template);
        write_rel32(&mut buf, 0x1C, 0xE9, 0x100);

        // Thunk 2 at +0x40 -> tail-jumps to Callee 2 (+0x180) -> calls Leaf 2 (+0x240, reads +0x104).
        buf[0x40..0x5C].copy_from_slice(&thunk_template);
        write_rel32(&mut buf, 0x5C, 0xE9, 0x180);

        // Callee 1 at +0x100: reads [rcx+0xE0], calls Leaf 1 (+0x200).
        buf[0x100..0x106].copy_from_slice(&[0x8B, 0x99, 0xE0, 0x00, 0x00, 0x00]);
        write_rel32(&mut buf, 0x110, 0xE8, 0x200);

        // Callee 2 at +0x180: reads [rcx+0xE8] (LG slot), calls Leaf 2 (+0x240).
        buf[0x180..0x186].copy_from_slice(&[0x8B, 0x99, 0xE8, 0x00, 0x00, 0x00]);
        write_rel32(&mut buf, 0x190, 0xE8, 0x240);

        // Leaf 1 at +0x200: movzx eax, byte ptr [rax + 0xE2]; ret.
        buf[0x200..0x208].copy_from_slice(&[0x0F, 0xB6, 0x80, 0xE2, 0x00, 0x00, 0x00, 0xC3]);

        // Leaf 2 at +0x240: movzx eax, word ptr [rax + 0x104]; ret.
        buf[0x240..0x248].copy_from_slice(&[0x0F, 0xB7, 0x80, 0x04, 0x01, 0x00, 0x00, 0xC3]);

        let resolved = resolve_feel_hooks_across_sections(&[(base_rva, &buf)]);
        assert_eq!(resolved.get_defense_material_variation_rva, Some(base_rva));
    }

    #[test]
    #[ignore = "reads local retail nightreign.exe (118 MB, read-only) to prove hits == 1"]
    fn test_retail_nightreign_exe_feel_hooks_live() {
        let Some(exe_path) = crate::assets::default_game_dir().map(|d| d.join("nightreign.exe"))
        else {
            return;
        };
        if !exe_path.is_file() {
            return;
        }
        let raw = std::fs::read(exe_path).expect("read retail nightreign.exe");
        assert!(raw.len() > 0x400 && &raw[0..2] == b"MZ");
        let e_lfanew = u32::from_le_bytes(raw[0x3C..0x40].try_into().unwrap()) as usize;
        assert_eq!(&raw[e_lfanew..e_lfanew + 4], b"PE\0\0");
        let num_sections =
            u16::from_le_bytes(raw[e_lfanew + 6..e_lfanew + 8].try_into().unwrap()) as usize;
        let opt_size =
            u16::from_le_bytes(raw[e_lfanew + 20..e_lfanew + 22].try_into().unwrap()) as usize;
        let sec_table = e_lfanew + 24 + opt_size;

        const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
        let mut text_sections: Vec<(usize, &[u8])> = Vec::new();
        for idx in 0..num_sections {
            let off = sec_table + idx * 40;
            let name = &raw[off..off + 8];
            let rva = u32::from_le_bytes(raw[off + 12..off + 16].try_into().unwrap()) as usize;
            let raw_size =
                u32::from_le_bytes(raw[off + 16..off + 20].try_into().unwrap()) as usize;
            let raw_ptr = u32::from_le_bytes(raw[off + 20..off + 24].try_into().unwrap()) as usize;
            let chars = u32::from_le_bytes(raw[off + 36..off + 40].try_into().unwrap());
            if name == b".text\0\0\0" && (chars & IMAGE_SCN_MEM_EXECUTE) != 0 && raw_size > 0 {
                text_sections.push((rva, &raw[raw_ptr..raw_ptr + raw_size]));
            }
        }
        assert_eq!(
            text_sections.len(),
            2,
            "retail nightreign.exe has two .text sections"
        );

        let resolved = resolve_feel_hooks_across_sections(&text_sections);
        assert_eq!(resolved.emit_chr_movement_sound_rva, Some(0x004C_4020));
        assert_eq!(resolved.footstep_args_builder_rva, Some(0x00F0_9050));
        assert_eq!(resolved.armor_foley_args_builder_rva, Some(0x00F0_8F00));
        assert_eq!(resolved.update_remo_equip_sound_rva, Some(0x00BC_2E20));
        assert_eq!(
            resolved.get_defense_material_variation_rva,
            Some(0x0045_ABF0)
        );
        assert_eq!(resolved.get_defense_material_sfx_rva, Some(0x0045_ABC0));
        assert_eq!(resolved.get_player_foot_decal_info_rva, Some(0x0044_3840));
        assert_eq!(resolved.get_chr_foot_decal_id_rva, Some(0x0044_3A70));

        // Cross-check both footprint decal hooks resolve the exact same `GetAutoFootEffectDecalBaseId`
        // callee (`0x00E99FB0`).
        assert_eq!(
            find_foot_decal_getter_callee(&text_sections, 0x0044_3840, 0x100),
            Some(0x00E9_9FB0)
        );
        assert_eq!(
            find_foot_decal_getter_callee(&text_sections, 0x0044_3A70, 0xD0),
            Some(0x00E9_9FB0)
        );
    }
}
