//! Native `CS::MainDialog` (`02_000_IngameTop`, `menu_id = 0x012C`) dynamic tail-tab hook,
//! Scaleform custom tab-icon injection, native menu SE playback, and live menu state bridge.
//!
//! Architecture:
//! - **Dynamic tail-tab injection**: Appends a `TabItem` (`tab_id = 0x4844` / `"HD"`, `factory = NULL`,
//!   localized title `"外观"` / `"Appearance"`) to `CS::MainDialog`'s `TabListDataSource`
//!   (`std::vector<TabItem*>`) before `TabBar::Init` binds Scaleform, allowing the native 4-slot
//!   scrolling `ListWidget` (`Item_0_0..Item_0_3`) to manage any number of tabs alongside other mods.
//! - **Scaleform custom icon injection (`ScaleformTexRepositoryImp::LookupIcon`)**: When supplied
//!   RGBA icon bytes via `install_for_process_with_icon`, resamples them to `148×148` straight-RGBA
//!   selected (`MENU_MenuIcon_49999`) and unselected (`MENU_MenuIcon_49998`) sprites, constructs
//!   `Scaleform::Render::RawImage` (`Image_R8G8B8A8` -> `DXGI_FORMAT_R8G8B8A8_UNORM`) and
//!   `CS::ScaleformImageResource` on Scaleform's `MemoryHeap`, and delegates GPU upload and
//!   lifetime management to Scaleform's `D3D12::TextureManager`. Falls back to native mirror icons
//!   (`40335` / `40329`) if no icon is provided or if icon hook resolution fails.
//! - **Native menu sound effects (`MenuSE_Flush` / `PlayMenuSE`)**: Render-thread callers enqueue
//!   native menu SE requests (`play_hover_se` / `play_equip_se`) into a lock-free atomic slot that
//!   is drained on the main UI thread inside our `MenuSE_Flush` (`0x008701D0`) detour via
//!   `PlayMenuSE` (`0x00870290`) immediately before the frame's menu SE flush runs.
//! - **Null-child lifecycle**: `MainDialog::OnTabChanged` (`0x009E3F10`) hides the previous child
//!   dialog when `factory == NULL`, `MainDialog::vf[14]` (`0x009E3070`) keeps `MainDialog` focused,
//!   and `MainDialog::ctor` (`0x009E2652`) resets `tab_id >= 7` to Equipment (`1`) on reopen.
//! - **Hook and thread-safety boundaries**: Hooks only clean-prologue functions
//!   (`TabBar::FindIndexByTabId`, `MainDialog::~MainDialog`, and optionally
//!   `ScaleformTexRepositoryImp::LookupIcon` and `MenuSE_Flush`) validated by unique AOBs and
//!   call-target cross-checks across executable `.text` sections. Render-thread queries and SE
//!   enqueue operations are lock-free and `VirtualQuery`-guarded; if initialization fails, the
//!   bridge reports `NativeMenuState::Closed` while `Ctrl+'` standalone mode remains active.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use minhook::MinHook;
use windows::core::{w, PCWSTR};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY,
    PAGE_READWRITE, PAGE_WRITECOPY,
};

use crate::hooks::{enumerate_pe_text_sections, resolve_rel32_call, resolve_rip_rel32, scan_aob};
use crate::i18n::ResolvedLang;

// ============================================================================
// Public Constants (Verified Retail `nightreign.exe` & `01_common_h.sblytbnd`)
// ============================================================================

/// Custom `TabItem::tab_id` (`"HD"`) appended to the tail of `CS::MainDialog`'s `TabBar`.
///
/// Avoids all vanilla `tab_id` values (`0..=5`) and passes `>= 7` in `MainDialog::ctor`
/// (`0x009E2652`), ensuring clean fallback to Equipment (`1`) on reopen even after uninstall.
pub const APPEARANCE_TAB_ID: i32 = 0x4844;

/// Retail `MenuWindow` ID for `CS::MainDialog` (`02_000_IngameTop`).
pub const MENU_ID_MAIN_DIALOG: u16 = 0x012C;

/// `IconDesc::sheet_type = 3` -> `MENU_MenuIcon_%05d` in `SB_MenuIcon_0` (`0x039A9C90` table).
pub const APPEARANCE_ICON_SHEET_TYPE: u8 = 3;

/// Fallback selected/focused 148×148 glowing gothic dressing mirror (`MENU_MenuIcon_40335.png`),
/// matching Nightreign's native glowing top-bar tab icons (`40102`/`40103`/`40104`/`40430`).
pub const APPEARANCE_ICON_ID_SELECTED: i32 = 40335;

/// Fallback unselected 148×148 matte blue-silver gothic dressing mirror (`MENU_MenuIcon_40329.png`),
/// matching Nightreign's native unselected top-bar tab icons (`40105`/`40106`/`40107`/`40431`).
pub const APPEARANCE_ICON_ID_NORMAL: i32 = 40329;

/// Unused custom `MENU_MenuIcon_%05d` ID served by our native Scaleform `RawImage` hook when
/// the Appearance tab is selected/focused (`MENU_MenuIcon_49999`).
pub const APPEARANCE_CUSTOM_ICON_ID_SELECTED: i32 = 49999;

/// Unused custom `MENU_MenuIcon_%05d` ID served by our native Scaleform `RawImage` hook when
/// the Appearance tab is unselected/matte (`MENU_MenuIcon_49998`).
pub const APPEARANCE_CUSTOM_ICON_ID_NORMAL: i32 = 49998;

/// Native menu cursor-move SE ID (`0`, priority `0`, channel `1`), used by `ListWidget` and
/// `EquipDialog` when moving focus between slots.
pub const MENU_SE_ID_CURSOR_MOVE: u32 = 0;

/// Native menu confirm/equip SE ID (`100` / `0x64`, priority `2`, channel `1`), used by
/// `EquipDialog` (`0x0097A3A8`) when confirming an equipment slot selection/swap.
pub const MENU_SE_ID_EQUIP_CONFIRM: u32 = 100;

/// Sentinel stored in `PENDING_MENU_SE` when no menu sound effect is queued.
const PENDING_MENU_SE_NONE: u32 = 0;
/// Pending-slot code for a cursor hover/focus move sound (`MENU_SE_ID_CURSOR_MOVE`, priority `0`).
const PENDING_MENU_SE_HOVER: u32 = 1;
/// Pending-slot code for an equipment confirm sound (`MENU_SE_ID_EQUIP_CONFIRM`, priority `2`).
const PENDING_MENU_SE_EQUIP: u32 = 2;

/// Native Scaleform `SB_MenuIcon_0` top-bar tab icon tile dimensions (`148×148` straight RGBA).
pub const SCALEFORM_TAB_ICON_DIM: u32 = 148;

/// Scaleform `ImageFormat::Image_R8G8B8A8` (`1`), mapped in `D3D12::TextureFormatTable` (`0x039F1970`)
/// directly to `DXGI_FORMAT_R8G8B8A8_UNORM` (`28`) with 4-bpp straight-RGBA `memcpy` upload.
const SCALEFORM_IMAGE_FORMAT_R8G8B8A8: u32 = 1;

/// Allocation size of `CS::ScaleformImageResource` on Scaleform's global `MemoryHeap` (`0x0443B458`).
const SCALEFORM_IMAGE_RESOURCE_SIZE: usize = 0x98;

/// Virtual table slot offsets verified on `Scaleform::MemoryHeap` and `Scaleform::Render::RawImage`.
const SCALEFORM_HEAP_ALLOC_VTBL_OFFSET: usize = 0x50;
const SCALEFORM_IMAGE_RELEASE_VTBL_OFFSET: usize = 0x10;
const SCALEFORM_RAW_IMAGE_PLANES_OFFSET: usize = 0x38;

/// Exact UTF-16LE `IconDesc::FormatName` strings intercepted in `ScaleformTexRepositoryImp::LookupIcon`.
static CUSTOM_ICON_NAME_SELECTED_UTF16: [u16; 20] = [
    b'M' as u16, b'E' as u16, b'N' as u16, b'U' as u16, b'_' as u16,
    b'M' as u16, b'e' as u16, b'n' as u16, b'u' as u16, b'I' as u16,
    b'c' as u16, b'o' as u16, b'n' as u16, b'_' as u16,
    b'4' as u16, b'9' as u16, b'9' as u16, b'9' as u16, b'9' as u16, 0,
];
static CUSTOM_ICON_NAME_NORMAL_UTF16: [u16; 20] = [
    b'M' as u16, b'E' as u16, b'N' as u16, b'U' as u16, b'_' as u16,
    b'M' as u16, b'e' as u16, b'n' as u16, b'u' as u16, b'I' as u16,
    b'c' as u16, b'o' as u16, b'n' as u16, b'_' as u16,
    b'4' as u16, b'9' as u16, b'9' as u16, b'9' as u16, b'8' as u16, 0,
];

/// Sanity upper bound on dynamic tabs in `TabListDataSource` (`std::vector<TabItem*>`).
const MAX_SANE_TABS: usize = 32;

/// Verified retail struct offsets within `MenuWindow`, `TabListDataSource`, and `TabItem`.
const MENU_WINDOW_ID_OFFSET: usize = 0x180;
const DATA_SOURCE_VEC_BEGIN_OFFSET: usize = 0x10;
const DATA_SOURCE_VEC_END_OFFSET: usize = 0x18;
const TAB_ITEM_ID_OFFSET: usize = 0x08;

/// Static NUL-terminated UTF-16LE titles passed into `TabItem`'s `DLBasicString` (`+0x90`).
/// `TabItem::~TabItem` only frees the embedded SSO/heap `DLString` (`+0x98`), never `+0x90`.
static TITLE_ZH_UTF16: &[u16] = &[0x5916, 0x89C2, 0]; // "外观\0"
static TITLE_EN_UTF16: &[u16] = &[
    b'A' as u16,
    b'p' as u16,
    b'p' as u16,
    b'e' as u16,
    b'a' as u16,
    b'r' as u16,
    b'a' as u16,
    b'n' as u16,
    b'c' as u16,
    b'e' as u16,
    0,
]; // "Appearance\0"
static EMPTY_UTF16: [u16; 1] = [0];

// ============================================================================
// Verified Retail AOB Signatures (`nightreign.exe`, TimeDateStamp=0x69E0DC2A)
// Each pattern resolves uniquely (`hits == 1`) across both `.text` sections.
// ============================================================================

/// Helper loading global `CSMenuManImp*` singleton (`0x03C149D8`, retail RVA `0x007EA2C0`, `hits == 1`).
const AOB_CS_MENU_MAN_STATE: &str =
    "48 8B 05 ?? ?? ?? ?? 48 85 C0 74 10 48 8B 40 08 80 B8 80 00 00 00 02 75 03 B0 01 C3 32 C0 C3";
const CS_MENU_MAN_DISP_OFFSET: usize = 3;
const CS_MENU_MAN_NEXT_IP_OFFSET: usize = 7;

/// `CSMenuManImp::UpdateMenuFlags` prologue (`retail RVA 0x007B58F0`, `hits == 1`).
const AOB_UPDATE_MENU_FLAGS: &str =
    "40 57 41 56 48 83 EC 28 4C 8B F1 48 89 5C 24 48 48 8D 4C 24 40 48 89 74 24 20 \
     BA 2D 01 00 00 E8 ?? ?? ?? ?? \
     49 8D B6 ?? ?? ?? ?? \
     0F B7 10 66 85 D2 74 15 48 8B CE \
     E8 ?? ?? ?? ?? 33 FF 24 07 3C 07";
const UPDATE_MENU_FLAGS_MAP_DISP_OFFSET: usize = 39;
const UPDATE_MENU_FLAGS_LOOKUP_E8_OFFSET: usize = 54;

/// Inner `UpdateMenuFlags` check (`retail RVA 0x007B59AC`, `hits == 1`).
const AOB_UPDATE_MENU_FLAGS_INGAME_TOP: &str =
    "BA 35 01 00 00 48 8D 4C 24 40 E8 ?? ?? ?? ?? 0F B7 10 66 85 D2 74 11 48 8B CE E8 ?? ?? ?? ?? \
     24 03 3C 03 0F 94 C1 EB 02 8B CF 84 C9 74 04 0F BA EB 08 \
     BA 2C 01 00 00 48 8D 4C 24 40 E8 ?? ?? ?? ?? 0F B7 10 66 85 D2 74 11 48 8B CE E8 ?? ?? ?? ?? \
     24 07 3C 07 0F 94 C1 EB 02 8B CF 84 C9 74 09 0F BA E3 08 72 03 83 CB 10";

/// `UpdateMenuFlags` epilogue (`retail RVA 0x007B5BA3`, `hits == 1`), extracting `[CSMenuManImp + 0xA0]` (`InGameMenuCtrl*`).
const AOB_UPDATE_MENU_FLAGS_TAIL: &str =
    "48 8B 74 24 20 48 8B 6C 24 50 85 FF 75 1C \
     49 8B 86 ?? ?? ?? ?? 48 85 C0 74 10 \
     48 83 B8 ?? ?? ?? ?? 00 B9 04 00 20 00 0F 45 F9 8B C7 \
     48 83 C4 28 41 5E 5F C3";
const UPDATE_MENU_FLAGS_CTRL_DISP_OFFSET: usize = 17;
const UPDATE_MENU_FLAGS_BODY_SCAN_WINDOW: usize = 0x320;

/// Active menu-window `std::map<u16, u8>` RB-tree lookup (`retail RVA 0x007B7710`, `hits == 1`).
const AOB_MENU_MAP_LOOKUP: &str =
    "4C 8B 41 08 49 8B C8 49 8B 40 08 80 78 19 00 75 18 \
     66 39 50 1A 73 06 48 8B 40 10 EB 06 4C 8B C0 48 8B 00 \
     80 78 19 00 74 E8 41 80 78 19 00 75 12 66 41 3B 50 1A \
     72 0B 4C 3B C1 74 06 41 0F B6 40 1C C3 32 C0 C3";

/// `CSMenuManImp::Update` tail calling `MenuSE_Flush` (`+0`) and `UpdateMenuFlags` (`+8`),
/// storing `[rbx + 0x48]` (`retail RVA 0x007B61BA`, `hits == 1`).
const AOB_MENU_FLAGS_STORE: &str =
    "E8 ?? ?? ?? ?? 48 8B CB E8 ?? ?? ?? ?? 89 43 ?? 48 83 C4 30 41 5F 41 5E 41 5C 5F 5E 5B 5D C3";
const MENU_FLAGS_STORE_SE_FLUSH_E8_OFFSET: usize = 0;
const MENU_FLAGS_STORE_CALL_E8_OFFSET: usize = 8;
const MENU_FLAGS_STORE_DISP8_OFFSET: usize = 15;

/// `MenuSE_Flush` (`retail RVA 0x008701D0`, clean prologue, `hits == 1`), invoked every frame on
/// the main UI thread from `CSMenuManImp::Update` (`0x007B61BA`).
const AOB_MENU_SE_FLUSH: &str =
    "40 53 48 83 EC 40 8B 0D ?? ?? ?? ?? 48 8D 1D ?? ?? ?? ?? 85 C9 78 2C \
     8B 05 ?? ?? ?? ?? 39 05 ?? ?? ?? ?? 7F 78 39 0D ?? ?? ?? ?? 74 70 \
     E8 ?? ?? ?? ?? 8B 15 ?? ?? ?? ?? 8B 0D ?? ?? ?? ?? E8 ?? ?? ?? ??";
const MENU_SE_FLUSH_PENDING_SE_DISP_OFFSET: usize = 8;
const MENU_SE_FLUSH_PENDING_SE_NEXT_IP_OFFSET: usize = 12;
const MENU_SE_FLUSH_PENDING_PRI_DISP_OFFSET: usize = 25;
const MENU_SE_FLUSH_PENDING_PRI_NEXT_IP_OFFSET: usize = 29;
const MENU_SE_FLUSH_PLAY_IMM_E8_OFFSET: usize = 62;

/// `PlayMenuSE` (`retail RVA 0x00870290`, clean prologue, `hits == 1`), queueing a `MenuSeRequest`
/// for the current frame (`channel == 1`) or dispatching immediate channels (`MenuSE_PlayImmediate`).
const AOB_PLAY_MENU_SE: &str =
    "40 53 48 83 EC 20 8B 11 48 8B D9 85 D2 78 79 8B 41 08 83 F8 FF 74 71 \
     83 F8 07 75 11 E8 ?? ?? ?? ?? 8B 0B 48 83 C4 20 5B E9 ?? ?? ?? ?? \
     83 F8 05 75 15 8B C8 E8 ?? ?? ?? ?? 84 C0 74 4B 48 83 C4 20 5B E9 ?? ?? ?? ?? \
     83 F8 01 75 28 8B 41 04 39 05 ?? ?? ?? ?? 7F 31 0F 10 01 0F 11 05 ?? ?? ?? ??";
const PLAY_MENU_SE_PENDING_PRI_DISP_OFFSET: usize = 81;
const PLAY_MENU_SE_PENDING_PRI_NEXT_IP_OFFSET: usize = 85;
const PLAY_MENU_SE_PENDING_SE_DISP_OFFSET: usize = 93;
const PLAY_MENU_SE_PENDING_SE_NEXT_IP_OFFSET: usize = 97;
const PLAY_MENU_SE_TAIL_JMP_IMM_OFFSET: usize = 131;

/// `TabBar::FindIndexByTabId` (`retail RVA 0x009E4A40`, clean 22-byte prologue, `hits == 1`).
///
/// Called from `MainDialog::ctor` (`0x009E26A0`) after `TabBar::AddTab` calls and before
/// `TabBar::Init` binds Scaleform. Byte `+18..+22` extracts `data_source_offset` (`0x960`).
const AOB_TAB_BAR_FIND_INDEX_BY_TAB_ID: &str =
    "48 89 5C 24 08 48 89 74 24 10 57 48 83 EC 20 48 8D B9 ?? ?? ?? ?? 8B F2 48 8B 07 48 8B CF 33 DB";
const FIND_INDEX_DATA_SOURCE_DISP_OFFSET: usize = 18;

/// `MainDialog::~MainDialog` (`retail RVA 0x009E2920`, clean 22-byte prologue, `hits == 1`).
///
/// Byte `+38..+42` extracts `tab_bar_offset` (`0xDF0`); byte `+42` is `CALL TabBar::GetSelectedIndex`
/// (`0x009E4990`), which jumps to `ListWidget::GetSelectedIndex` (`0x00781A50`) to extract
/// `list_widget_offset` (`0x10`) and `selected_index_offset` (`0xD4`) dynamically.
const AOB_MAIN_DIALOG_DTOR: &str =
    "48 89 4C 24 08 53 55 56 57 48 83 EC 38 48 8B F9 \
     48 8D 05 ?? ?? ?? ?? 48 89 01 \
     80 B9 ED 0D 00 00 00 74 35 \
     48 81 C1 ?? ?? ?? ?? \
     E8 ?? ?? ?? ??";
const MAIN_DIALOG_DTOR_TAB_BAR_DISP_OFFSET: usize = 38;
const MAIN_DIALOG_DTOR_GET_SEL_E8_OFFSET: usize = 42;

/// `TabListDataSource::PushBack` (`retail RVA 0x008DA860`, clean prologue, `hits == 1`).
/// Allocates a `0x190`-byte `TabItem` on FromSoft's UI heap (`0x03C2DA78`) and appends it.
const AOB_TAB_LIST_PUSH_BACK: &str =
    "48 89 5C 24 08 48 89 6C 24 10 48 89 74 24 18 57 48 83 EC 50 \
     49 8B F9 49 8B F0 8B EA 48 8B D9 \
     4C 8B 05 ?? ?? ?? ?? 4C 89 44 24 40 \
     BA 08 00 00 00 B9 90 01 00 00";

/// `MainDialog::ctor` call sequence (`retail RVA 0x009E269B`, `hits == 1`) cross-checking
/// `CALL TabBar::FindIndexByTabId` at `+5`.
const AOB_MAIN_DIALOG_CTOR_FIND_IDX: &str =
    "8B D3 49 8B CE E8 ?? ?? ?? ?? 8B D8 48 8D 4D F0 E8 ?? ?? ?? ?? 48 8B D0 44 8B C3 49 8B CE E8 ?? ?? ?? ??";
const MAIN_DIALOG_CTOR_FIND_IDX_E8_OFFSET: usize = 5;

/// `CS::ScaleformTexRepositoryImp::LookupIcon` (`retail RVA 0x00EB2820`, clean 28-byte prologue, `hits == 1`).
///
/// Called by `Scaleform_SetIcon` (`0x00794FF8` / `0x0079505E`) to resolve `MENU_MenuIcon_%05d`
/// names into `CS::ScaleformImageResource*` handles for Scaleform `DrawShape::BeginBitmapFill`.
const AOB_SF_LOOKUP_ICON: &str =
    "48 89 5C 24 20 55 56 57 41 54 41 55 41 56 41 57 \
     48 8D 6C 24 D9 48 81 EC A0 00 00 00 \
     48 8B 05 ?? ?? ?? ?? 48 33 C4 48 89 45 17 4D 8B F8 4C 8B F2";
const SF_LOOKUP_ICON_BODY_SCAN_WINDOW: usize = 0x2C0;

/// Inner `LookupIcon` allocation & construction block (`retail RVA 0x00EB2A03`, `hits == 1`).
/// Extracts `Scaleform::MemoryHeap*` global (`0x0443B458`) at `+3..+7` and
/// `CS::ScaleformImageResource::ctor` (`0x00EAFF50`) from `CALL` at `+46`.
const AOB_SF_LOOKUP_ALLOC_CTOR: &str =
    "48 8B 0D ?? ?? ?? ?? 48 8B 01 45 33 C0 BA 98 00 00 00 FF 50 50 \
     48 89 45 BF 48 85 C0 74 1A 41 B9 01 00 00 00 4C 8B 45 AF 49 8B D7 48 8B C8 \
     E8 ?? ?? ?? ??";
const SF_LOOKUP_ALLOC_HEAP_DISP_OFFSET: usize = 3;
const SF_LOOKUP_ALLOC_HEAP_NEXT_IP_OFFSET: usize = 7;
const SF_LOOKUP_ALLOC_CTOR_E8_OFFSET: usize = 46;

/// Inner `LookupIcon` refcount block (`retail RVA 0x00EB2A5A`, `hits == 1`).
/// Extracts & cross-checks `Resource::AddRef` (`0x012A4400`, calls at `+8` and `+31`)
/// and `Resource::Release` (`0x012A4420`, calls at `+23` and `+54`).
const AOB_SF_LOOKUP_ADDREF_RELEASE: &str =
    "E8 ?? ?? ?? ?? 48 8B CF E8 ?? ?? ?? ?? 48 8B DF 48 89 5D B7 \
     48 8B CF E8 ?? ?? ?? ?? 48 8B CF E8 ?? ?? ?? ?? \
     49 89 1E C7 45 AB 01 00 00 00 48 85 DB 74 09 48 8B CB E8 ?? ?? ?? ??";
const SF_LOOKUP_ADDREF1_E8_OFFSET: usize = 8;
const SF_LOOKUP_RELEASE1_E8_OFFSET: usize = 23;
const SF_LOOKUP_ADDREF2_E8_OFFSET: usize = 31;
const SF_LOOKUP_RELEASE2_E8_OFFSET: usize = 54;

/// `Scaleform_SetIcon` callsite (`retail RVA 0x00794FB3`, `hits == 1`).
/// Cross-checks `CALL LookupIcon` at `+69` and extracts `ScaleformTexRepositoryImp*` global
/// (`0x03C28D98`) from both `MOV RCX, [rip+disp]` loads at `+3..+10` and `+54..+61`.
const AOB_SF_SET_ICON_LOOKUP: &str =
    "4C 8B F8 48 8B 0D ?? ?? ?? ?? 48 85 C9 75 2E \
     48 8D 0D ?? ?? ?? ?? E8 ?? ?? ?? ?? 4C 8B C8 4C 8D 05 ?? ?? ?? ?? \
     BA B8 00 00 00 48 8D 0D ?? ?? ?? ?? E8 ?? ?? ?? ?? \
     48 8B 0D ?? ?? ?? ?? 4D 8B C7 48 8D 54 24 20 E8 ?? ?? ?? ??";
const SF_SET_ICON_REPO_DISP1_OFFSET: usize = 6;
const SF_SET_ICON_REPO_NEXT1_OFFSET: usize = 10;
const SF_SET_ICON_REPO_DISP2_OFFSET: usize = 57;
const SF_SET_ICON_REPO_NEXT2_OFFSET: usize = 61;
const SF_SET_ICON_LOOKUP_E8_OFFSET: usize = 69;

/// `Scaleform::Render::RawImage::Create` (`retail RVA 0x01290C90`, clean prologue, `hits == 1`).
/// Cross-checks `CMOVE RCX, [rip+disp]` at `+48..+56` against `Scaleform::MemoryHeap*` (`0x0443B458`).
const AOB_SF_RAW_IMAGE_CREATE: &str =
    "48 89 5C 24 08 4C 89 44 24 18 89 54 24 10 \
     55 56 57 41 54 41 55 41 56 41 57 48 83 EC 30 \
     44 8B E1 45 8B F9 48 8B 8C 24 90 00 00 00 8B C2 48 85 C9 \
     48 0F 44 0D ?? ?? ?? ?? 48 89 8C 24 90 00 00 00";
const SF_RAW_IMAGE_HEAP_DISP_OFFSET: usize = 52;
const SF_RAW_IMAGE_HEAP_NEXT_IP_OFFSET: usize = 56;

// ============================================================================
// Verified `[CSMenuManImp + 0x48]` Frame Bitmask Constants (`0x007B58F0`)
// ============================================================================

/// Bit 0 (`0x0000_0001`): `menu_id 0x012D` (`02_013_Equip`) open & focused (`& 7 == 7`).
pub const MENU_FLAG_EQUIP: u32 = 1 << 0;
/// Bit 2 (`0x0000_0004`): `[CSMenuManImp + 0x118] != 0` (generic modal / menu blocker flag).
pub const MENU_FLAG_MODAL_BLOCK: u32 = 1 << 2;
/// Bit 4 (`0x0000_0010`): `menu_id 0x012C` (`02_000_IngameTop` / `MainDialog`) open & focused.
pub const MENU_FLAG_INGAME_TOP: u32 = 1 << 4;
/// Bit 8 (`0x0000_0100`): `menu_id 0x0135` (`02_120_WorldMap` / full-screen Map) visible.
pub const MENU_FLAG_WORLD_MAP: u32 = 1 << 8;
/// Bit 13 (`0x0000_2000`): `menu_id 0x012E` (`02_070_Status`) open & focused.
pub const MENU_FLAG_STATUS: u32 = 1 << 13;
/// Bit 15 (`0x0000_8000`): `menu_id 0x0130` (`02_040_OptionSetting`) open & focused.
pub const MENU_FLAG_SYSTEM: u32 = 1 << 15;
/// Union of all frame bits corresponding to Nightreign's in-game `Esc` `MainDialog` (`0x012C`).
pub const MENU_FLAGS_ESC_MENU_ANY: u32 =
    MENU_FLAG_INGAME_TOP | MENU_FLAG_EQUIP | MENU_FLAG_STATUS | MENU_FLAG_SYSTEM;

/// Sentinel stored in `last_logged_raw_flags` before the first live memory read completes.
const RAW_FLAGS_UNINITIALIZED: u32 = u32::MAX;

// ============================================================================
// Public Native Menu State & Resolved Metadata Types
// ============================================================================

/// Snapshot of Nightreign's live `CS::MainDialog` (`02_000_IngameTop`) top-bar state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeMenuState {
    /// `CS::MainDialog` is not open (normal gameplay, loading, title screen, fade-out, or modal).
    Closed,
    /// `CS::MainDialog` is open on a native game tab (`0`=Map, `1`=Equip, `2`=Status, `3/4`=Archive, `5`=System, or another mod's tab).
    NativeTab {
        tab_id: i32,
        index: usize,
        total_tabs: usize,
    },
    /// `CS::MainDialog` is open and our dynamically appended tail `Appearance` tab (`0x4844`) is active.
    AppearanceTabActive {
        index: usize,
        total_tabs: usize,
    },
}

/// Resolved & cross-verified retail addresses/offsets for the live `CSMenuManImp` probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedMenuProbe {
    pub cs_menu_man_slot_rva: usize,
    pub update_menu_flags_rva: usize,
    pub menu_map_lookup_rva: usize,
    pub menu_flags_store_rva: usize,
    pub menu_flags_offset: usize,
    pub menu_state_map_offset: usize,
    pub in_game_ctrl_offset: usize,
}

/// Resolved & cross-verified retail hook targets & struct offsets for `CS::MainDialog` tail injection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedMainDialogHooks {
    pub find_index_by_tab_id_rva: usize,
    pub main_dialog_dtor_rva: usize,
    pub tab_list_push_back_rva: usize,
    pub tab_bar_get_selected_index_rva: usize,
    pub list_widget_get_selected_index_rva: usize,
    pub tab_bar_offset: usize,
    pub list_widget_offset: usize,
    pub selected_index_offset: usize,
    pub data_source_offset: usize,
}

/// Resolved & 7-way cross-verified retail targets for native Scaleform custom tab-icon injection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedScaleformIconHooks {
    pub lookup_icon_rva: usize,
    pub raw_image_create_rva: usize,
    pub image_resource_ctor_rva: usize,
    pub resource_addref_rva: usize,
    pub resource_release_rva: usize,
    pub memory_heap_slot_rva: usize,
    pub tex_repo_slot_rva: usize,
}

/// Resolved & cross-verified retail targets for main-thread native menu SE playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedMenuSeHooks {
    pub menu_se_flush_rva: usize,
    pub play_menu_se_rva: usize,
    pub play_immediate_rva: usize,
    pub pending_slot_rva: usize,
}

// ============================================================================
// Exact C++ ABI Structs for `TabListDataSource::PushBack` (`0x008DA860`)
// Verified instruction-by-instruction against `0x008D9C30`, `0x005BEA10`,
// `0x00114AC0`, `0x00114A50`, `0x00791310`, `0x007863C0`, and `0x008D9DE0`.
// ============================================================================

/// 0x40-byte `IconDesc` passed to `TabListDataSource::PushBack` (args 3 & 4).
#[repr(C)]
#[derive(Clone, Copy)]
struct NativeIconDesc {
    _pad0: [u8; 0x34],
    /// `0.1f` (`0x3DCCCCCD`), matching `IconDesc_InitSub` (`0x00785380`) at `[sub + 0x1C]`.
    param_f32_bits: u32,
    /// Format table index at `0x039A9C90`: `3` = `MENU_MenuIcon_%05d`.
    sheet_type: u8,
    _pad1: [u8; 3],
    /// Icon ID inside the selected sheet (`40335` selected glow, `40329` normal matte).
    icon_id: i32,
}

impl NativeIconDesc {
    const fn menu_icon(icon_id: i32) -> Self {
        Self {
            _pad0: [0u8; 0x34],
            param_f32_bits: 0x3DCC_CCCD,
            sheet_type: APPEARANCE_ICON_SHEET_TYPE,
            _pad1: [0u8; 3],
            icon_id,
        }
    }
}

/// 0x40-byte `TabTitleStr` passed as arg 5 (`[rsp + 0x20]`) to `TabListDataSource::PushBack`.
///
/// `DLBasicString_Copy` (`0x005BEA10`) copies `static_wstr` directly into `[TabItem + 0x90]`,
/// which `TabItem::RenderCell` (`0x008DA0C2`) reads first and hands to `Scaleform_SetText`
/// (`"Cursor/Text_0"`). The embedded `DLString` (`+0x08..+0x38`) is kept empty (`len = 0`,
/// `encoding = 1`, `char_size = 2`, `flags = 0`) so `DLString::Assign` (`0x00114AC0`) stays in
/// inline SSO storage without heap allocation or `src` vtable dereference.
#[repr(C)]
#[derive(Clone, Copy)]
struct NativeTabTitleStr {
    static_wstr: *const u16, // +0x00
    dl_vtable: usize,        // +0x08 (unused when dl_flags & 1 == 0)
    dl_buf: *const u16,      // +0x10 -> &EMPTY_UTF16 (2-byte NUL copy)
    dl_len: usize,           // +0x18 -> 0
    dl_hash: u32,            // +0x20 -> 0
    dl_char_size: u16,       // +0x24 -> 2 (UTF-16LE)
    dl_encoding: u8,         // +0x26 -> 1 (UTF-16LE mode 0x00010002)
    dl_flags: u8,            // +0x27 -> 0 (bit 0 clear -> 0x00114A50 skips src vtable)
    _dl_sso_pad: [u8; 0x10], // +0x28..+0x38
    sentinel: u64,           // +0x38 -> u64::MAX (-1)
}

impl NativeTabTitleStr {
    fn for_lang(lang: ResolvedLang) -> Self {
        let title_ptr = match lang {
            ResolvedLang::Zh => TITLE_ZH_UTF16.as_ptr(),
            ResolvedLang::En => TITLE_EN_UTF16.as_ptr(),
        };
        Self {
            static_wstr: title_ptr,
            dl_vtable: 0,
            dl_buf: EMPTY_UTF16.as_ptr(),
            dl_len: 0,
            dl_hash: 0,
            dl_char_size: 2,
            dl_encoding: 1,
            dl_flags: 0,
            _dl_sso_pad: [0u8; 0x10],
            sentinel: u64::MAX,
        }
    }
}

/// 0x10-byte `MovieSpecInput` passed as arg 6 (`[rsp + 0x28]`) to `TabListDataSource::PushBack`.
/// Matches the native Archive tab (`0x009E2476`): `{ kind = 0x0B, mode = 1, movie_name = NULL }`.
#[repr(C)]
#[derive(Clone, Copy)]
struct NativeMovieSpecInput {
    kind: u32,
    mode: u8,
    _pad: [u8; 3],
    movie_name: *const u16,
}

impl NativeMovieSpecInput {
    const fn empty_ingame() -> Self {
        Self {
            kind: 0x0B,
            mode: 1,
            _pad: [0u8; 3],
            movie_name: std::ptr::null(),
        }
    }
}

/// 0x40-byte empty `std::function<MenuWindow*(MovieClip*)>` passed as arg 7 (`[rsp + 0x30]`).
/// `[+0x38] == 0` causes `TabItem::GetOrCreateDialog` (`0x008DA190`) to cleanly return `NULL`.
#[repr(C)]
#[derive(Clone, Copy)]
struct NativeEmptyFactory {
    raw: [u64; 8],
}

impl NativeEmptyFactory {
    const fn zeroed() -> Self {
        Self { raw: [0u64; 8] }
    }
}

// Compile-time ABI size guards matching retail `nightreign.exe` disassembly.
const _: () = assert!(std::mem::size_of::<NativeIconDesc>() == 0x40);
const _: () = assert!(std::mem::size_of::<NativeTabTitleStr>() == 0x40);
const _: () = assert!(std::mem::size_of::<NativeMovieSpecInput>() == 0x10);
const _: () = assert!(std::mem::size_of::<NativeEmptyFactory>() == 0x40);

/// `Scaleform::Render::ImageSize` passed by pointer (`r8`) to `RawImage::Create` (`0x01290C90`).
#[repr(C)]
#[derive(Clone, Copy)]
struct ScaleformImageSize {
    width: u32,
    height: u32,
}

/// `Scaleform::Render::ImagePlane` populated at `*(raw_image + 0x38)` by `RawImage::Create`.
#[repr(C)]
#[derive(Clone, Copy)]
struct ScaleformImagePlane {
    width: u32,
    height: u32,
    pitch: usize,
    data_size: usize,
    pdata: *mut u8,
}

const _: () = assert!(std::mem::size_of::<ScaleformImageSize>() == 0x08);
const _: () = assert!(std::mem::size_of::<ScaleformImagePlane>() == 0x20);

/// 0x18-byte request passed by pointer (`rcx`) to `PlayMenuSE` (`0x00870290`).
#[repr(C)]
#[derive(Clone, Copy)]
struct NativeMenuSeRequest {
    se_id: i32,
    priority: i32,
    channel: i32,
    _pad: u32,
    debug_tag: *const u16,
}

const _: () = assert!(std::mem::size_of::<NativeMenuSeRequest>() == 0x18);

impl NativeMenuSeRequest {
    fn from_pending_code(code: u32) -> Option<Self> {
        match code {
            PENDING_MENU_SE_HOVER => Some(Self {
                se_id: MENU_SE_ID_CURSOR_MOVE as i32,
                priority: 0,
                channel: 1,
                _pad: 0,
                debug_tag: EMPTY_UTF16.as_ptr(),
            }),
            PENDING_MENU_SE_EQUIP => Some(Self {
                se_id: MENU_SE_ID_EQUIP_CONFIRM as i32,
                priority: 2,
                channel: 1,
                _pad: 0,
                debug_tag: EMPTY_UTF16.as_ptr(),
            }),
            _ => None,
        }
    }
}

/// Precomputed `148×148` straight-RGBA custom icon bitmaps served to Scaleform's `RawImage` path.
struct CustomScaleformIcons {
    selected_rgba: Vec<u8>,
    normal_rgba: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CustomIconVariant {
    Selected,
    Normal,
}

// ============================================================================
// Process-Global MinHook Detour State (Main UI Thread Writes, Render Thread Reads)
// ============================================================================

type FindIndexByTabIdFn = unsafe extern "system" fn(*mut c_void, i32) -> i32;
type MainDialogDtorFn = unsafe extern "system" fn(*mut c_void);
type TabListPushBackFn = unsafe extern "system" fn(
    *mut c_void,              // rcx: TabListDataSource*
    i32,                      // edx: tab_id
    *const NativeIconDesc,    // r8:  selected_icon ("Cursor/ItemIcon")
    *const NativeIconDesc,    // r9:  normal_icon ("ItemIcon")
    *const NativeTabTitleStr, // [rsp+0x20]: title ("Cursor/Text_0")
    *const NativeMovieSpecInput, // [rsp+0x28]: movie_spec
    *const NativeEmptyFactory,   // [rsp+0x30]: child dialog factory (NULL)
    *const c_void,            // [rsp+0x38]: parent_movie (NULL)
);

type ScaleformLookupIconFn = unsafe extern "system" fn(
    *mut c_void,      // rcx: ScaleformTexRepositoryImp* this
    *mut *mut c_void, // rdx: ScaleformImageResource** out_res
    *const u16,       // r8:  const wchar_t* icon_name
) -> *mut *mut c_void;

type ScaleformRawImageCreateFn = unsafe extern "system" fn(
    u32,                       // ecx: ImageFormat (1 = Image_R8G8B8A8)
    u32,                       // edx: mip_levels (1)
    *const ScaleformImageSize, // r8:  &ImageSize { 148, 148 }
    u32,                       // r9d: use_flags (0)
    *mut c_void,               // [rsp+0x20]: MemoryHeap* (NULL -> global)
    *mut c_void,               // [rsp+0x28]: ImageUpdateSync* (NULL)
) -> *mut c_void;

type ScaleformHeapAllocFn = unsafe extern "system" fn(
    *mut c_void,   // rcx: Scaleform::MemoryHeap*
    usize,         // rdx: size (0x98)
    *const c_void, // r8:  AllocInfo* (NULL)
) -> *mut c_void;

type ScaleformImageResourceCtorFn = unsafe extern "system" fn(
    *mut c_void, // rcx: 0x98-byte heap buffer
    *const u16,  // rdx: const wchar_t* name
    *mut c_void, // r8:  Scaleform::Render::Image* (RawImage*)
    u32,         // r9d: use (1)
) -> *mut c_void;

type ScaleformResourceRefFn = unsafe extern "system" fn(*mut c_void);
type MenuSeFlushFn = unsafe extern "system" fn();
type PlayMenuSeFn = unsafe extern "system" fn(*const NativeMenuSeRequest);

struct MenuSeRuntime {
    play_menu_se_fn: PlayMenuSeFn,
}

unsafe impl Send for MenuSeRuntime {}
unsafe impl Sync for MenuSeRuntime {}

struct MenuHookRuntime {
    lang: ResolvedLang,
    tab_bar_offset: usize,
    data_source_offset: usize,
    push_back_fn: TabListPushBackFn,
    selected_icon_id: i32,
    normal_icon_id: i32,
}

struct ScaleformIconRuntime {
    raw_image_create_fn: ScaleformRawImageCreateFn,
    image_resource_ctor_fn: ScaleformImageResourceCtorFn,
    resource_addref_fn: ScaleformResourceRefFn,
    resource_release_fn: ScaleformResourceRefFn,
    memory_heap_slot: usize,
    tex_repo_slot: usize,
    icons: CustomScaleformIcons,
}

unsafe impl Send for ScaleformIconRuntime {}
unsafe impl Sync for ScaleformIconRuntime {}

/// Per-`MainDialog` session cache of the 2 live `CS::ScaleformImageResource*` handles
/// (`49999` selected, `49998` normal). Reused on tab switches while `MainDialog` is open
/// and released on `MainDialog::~MainDialog` so GPU resources do not outlive `D3D12::TextureManager`.
#[derive(Default)]
struct CustomIconCache {
    selected_res: usize,
    normal_res: usize,
}

/// RAII guard keeping installed MinHook detours alive for the lifetime of the DLL.
struct MenuHookGuard {
    targets: Vec<usize>,
}

unsafe impl Send for MenuHookGuard {}
unsafe impl Sync for MenuHookGuard {}

impl Drop for MenuHookGuard {
    fn drop(&mut self) {
        ACTIVE_MAIN_DIALOG.store(0, Ordering::Release);
        for &target in self.targets.iter().rev() {
            let ptr = target as *mut c_void;
            unsafe {
                let _ = MinHook::disable_hook(ptr);
                let _ = MinHook::remove_hook(ptr);
            }
        }
    }
}

static MENU_HOOK_RUNTIME: OnceLock<MenuHookRuntime> = OnceLock::new();
static SCALEFORM_ICON_RUNTIME: OnceLock<ScaleformIconRuntime> = OnceLock::new();
static MENU_SE_RUNTIME: OnceLock<MenuSeRuntime> = OnceLock::new();
static CUSTOM_ICON_CACHE: Mutex<CustomIconCache> = Mutex::new(CustomIconCache {
    selected_res: 0,
    normal_res: 0,
});
static MENU_HOOK_GUARD: OnceLock<MenuHookGuard> = OnceLock::new();
static ORIG_FIND_INDEX_BY_TAB_ID: AtomicUsize = AtomicUsize::new(0);
static ORIG_MAIN_DIALOG_DTOR: AtomicUsize = AtomicUsize::new(0);
static ORIG_SCALEFORM_LOOKUP_ICON: AtomicUsize = AtomicUsize::new(0);
static ORIG_MENU_SE_FLUSH: AtomicUsize = AtomicUsize::new(0);
/// Lock-free cross-thread SE slot written from the DX12 render thread (`play_hover_se` /
/// `play_equip_se`) and drained on the main UI thread inside `detour_menu_se_flush`.
static PENDING_MENU_SE: AtomicU32 = AtomicU32::new(PENDING_MENU_SE_NONE);
/// Pointer to the currently live `CS::MainDialog` (`0x012C`), updated atomically on
/// `TabBar::FindIndexByTabId` (in `MainDialog::ctor`) and cleared on `MainDialog::~MainDialog`.
static ACTIVE_MAIN_DIALOG: AtomicUsize = AtomicUsize::new(0);

/// Detour on `MenuSE_Flush` (`0x008701D0`, main UI thread, invoked once per frame from
/// `CSMenuManImp::Update`).
///
/// Drains any queued render-thread SE request via `PlayMenuSE` immediately before the original
/// flush commits the frame's highest-priority sound to `CSSound::PlaySE`.
unsafe extern "system" fn detour_menu_se_flush() {
    let pending = PENDING_MENU_SE.swap(PENDING_MENU_SE_NONE, Ordering::AcqRel);
    if pending != PENDING_MENU_SE_NONE {
        if let (Some(rt), Some(req)) = (
            MENU_SE_RUNTIME.get(),
            NativeMenuSeRequest::from_pending_code(pending),
        ) {
            (rt.play_menu_se_fn)(&req);
        }
    }

    let orig_addr = ORIG_MENU_SE_FLUSH.load(Ordering::Acquire);
    if orig_addr != 0 {
        let orig_fn: MenuSeFlushFn = std::mem::transmute(orig_addr);
        orig_fn();
    }
}

/// Enqueues a pending menu SE code into `slot`, keeping the higher-priority request when both
/// a hover (`1`) and an equip confirm (`2`) arrive before the next main-thread frame flush.
#[inline]
fn enqueue_pending_menu_se(slot: &AtomicU32, next_code: u32) {
    let mut cur = slot.load(Ordering::Acquire);
    loop {
        if cur >= next_code {
            return;
        }
        match slot.compare_exchange_weak(cur, next_code, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return,
            Err(observed) => cur = observed,
        }
    }
}

/// Detour on `TabBar::FindIndexByTabId` (`0x009E4A40`, main UI thread).
///
/// Invoked once per `MainDialog::ctor` (`0x009E26A0`), after `TabBar::AddTab` calls and before
/// `TabBar::Init` binds the data source to Scaleform.
unsafe extern "system" fn detour_tab_bar_find_index_by_tab_id(
    tab_bar: *mut c_void,
    target_tab_id: i32,
) -> i32 {
    if let Some(rt) = MENU_HOOK_RUNTIME.get() {
        try_append_appearance_tab_on_ui_thread(tab_bar as usize, rt);
    }

    let orig_addr = ORIG_FIND_INDEX_BY_TAB_ID.load(Ordering::Acquire);
    if orig_addr == 0 {
        return -1;
    }
    let orig_fn: FindIndexByTabIdFn = std::mem::transmute(orig_addr);
    orig_fn(tab_bar, target_tab_id)
}

/// Detour on `MainDialog::~MainDialog` (`0x009E2920`, main UI thread).
///
/// Clears `ACTIVE_MAIN_DIALOG` before member destructors tear down `TabListDataSource`, then
/// releases our cached custom Scaleform `ImageResource` refs once `MainDialog` has detached.
unsafe extern "system" fn detour_main_dialog_dtor(main_dialog: *mut c_void) {
    let dialog_addr = main_dialog as usize;
    let _ = ACTIVE_MAIN_DIALOG.compare_exchange(
        dialog_addr,
        0,
        Ordering::AcqRel,
        Ordering::Acquire,
    );

    let orig_addr = ORIG_MAIN_DIALOG_DTOR.load(Ordering::Acquire);
    if orig_addr != 0 {
        let orig_fn: MainDialogDtorFn = std::mem::transmute(orig_addr);
        orig_fn(main_dialog);
    }

    release_cached_custom_icons_on_ui_thread();
}

/// Detour on `CS::ScaleformTexRepositoryImp::LookupIcon` (`0x00EB2820`, main UI thread).
///
/// Intercepts only our two reserved custom icon names (`MENU_MenuIcon_49999` and `MENU_MenuIcon_49998`);
/// all other lookups pass through to the original implementation.
unsafe extern "system" fn detour_scaleform_lookup_icon(
    repo: *mut c_void,
    out_res: *mut *mut c_void,
    icon_name: *const u16,
) -> *mut *mut c_void {
    if !out_res.is_null() && !icon_name.is_null() {
        if let Some(variant) = match_custom_icon_name_ptr(icon_name) {
            if let Some(rt) = SCALEFORM_ICON_RUNTIME.get() {
                if let Some(res_ptr) = get_or_create_custom_icon_resource(rt, variant, icon_name) {
                    *out_res = res_ptr;
                    return out_res;
                }
            }
        }
    }

    let orig_addr = ORIG_SCALEFORM_LOOKUP_ICON.load(Ordering::Acquire);
    if orig_addr == 0 {
        if !out_res.is_null() {
            *out_res = std::ptr::null_mut();
        }
        return out_res;
    }
    let orig_fn: ScaleformLookupIconFn = std::mem::transmute(orig_addr);
    orig_fn(repo, out_res, icon_name)
}

unsafe fn match_custom_icon_name_ptr(icon_name: *const u16) -> Option<CustomIconVariant> {
    let addr = icon_name as usize;
    if addr < 0x10000 {
        return None;
    }
    // Fast rejection on the first UTF-16 code unit ('M') before touching VirtualQuery.
    let first = safe_read_u16(addr)?;
    if first != b'M' as u16 {
        return None;
    }
    if !is_readable_memory(addr, CUSTOM_ICON_NAME_SELECTED_UTF16.len() * 2) {
        return None;
    }
    let slice = std::slice::from_raw_parts(icon_name, CUSTOM_ICON_NAME_SELECTED_UTF16.len());
    match_custom_icon_name_utf16(slice)
}

/// Returns the cached `CS::ScaleformImageResource*` (with caller refcount already incremented via
/// atomic `Resource::AddRef`) or creates a native `RawImage` + `ScaleformImageResource` on demand.
unsafe fn get_or_create_custom_icon_resource(
    rt: &ScaleformIconRuntime,
    variant: CustomIconVariant,
    icon_name: *const u16,
) -> Option<*mut c_void> {
    let mut cache = CUSTOM_ICON_CACHE.lock().ok()?;
    let cached_slot = match variant {
        CustomIconVariant::Selected => &mut cache.selected_res,
        CustomIconVariant::Normal => &mut cache.normal_res,
    };
    if *cached_slot != 0 {
        let res = *cached_slot as *mut c_void;
        (rt.resource_addref_fn)(res);
        return Some(res);
    }

    let pixels = match variant {
        CustomIconVariant::Selected => &rt.icons.selected_rgba,
        CustomIconVariant::Normal => &rt.icons.normal_rgba,
    };
    let res = create_scaleform_image_resource_from_rgba(rt, icon_name, pixels)?;
    // `ctor` initializes refcount = 1 (owned by our cache); add 1 more ref for the caller.
    (rt.resource_addref_fn)(res);
    *cached_slot = res as usize;
    log::info!(
        "MenuBridge: uploaded custom Scaleform RawImage icon ({:?}, {}x{}, res=0x{:X})",
        variant,
        SCALEFORM_TAB_ICON_DIM,
        SCALEFORM_TAB_ICON_DIM,
        res as usize
    );
    Some(res)
}

/// Constructs a native `Scaleform::Render::RawImage` (`148×148`, `Image_R8G8B8A8`), copies straight
/// RGBA pixels into its `ImagePlane::pdata`, and wraps it in a `CS::ScaleformImageResource`
/// allocated on Scaleform's global `MemoryHeap` (`0x0443B458`).
unsafe fn create_scaleform_image_resource_from_rgba(
    rt: &ScaleformIconRuntime,
    icon_name: *const u16,
    rgba_148: &[u8],
) -> Option<*mut c_void> {
    let dim = SCALEFORM_TAB_ICON_DIM as usize;
    let row_bytes = dim * 4;
    if rgba_148.len() != dim * row_bytes {
        return None;
    }

    let heap_ptr = safe_read_usize(rt.memory_heap_slot)?;
    if heap_ptr < 0x10000 {
        return None;
    }
    let heap_vtbl = safe_read_usize(heap_ptr)?;
    let heap_alloc_addr = safe_read_usize(heap_vtbl.checked_add(SCALEFORM_HEAP_ALLOC_VTBL_OFFSET)?)?;
    if heap_alloc_addr < 0x10000 {
        return None;
    }
    let heap_alloc_fn: ScaleformHeapAllocFn = std::mem::transmute(heap_alloc_addr);

    let size = ScaleformImageSize {
        width: SCALEFORM_TAB_ICON_DIM,
        height: SCALEFORM_TAB_ICON_DIM,
    };
    let raw_img = (rt.raw_image_create_fn)(
        SCALEFORM_IMAGE_FORMAT_R8G8B8A8,
        1,
        &size,
        0,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    );
    if raw_img.is_null() {
        log::warn!("MenuBridge: Scaleform RawImage::Create returned null");
        return None;
    }

    let release_raw_image = |img: *mut c_void| {
        if let Some(vtbl) = safe_read_usize(img as usize) {
            if let Some(rel_addr) =
                safe_read_usize(vtbl.checked_add(SCALEFORM_IMAGE_RELEASE_VTBL_OFFSET).unwrap_or(0))
            {
                if rel_addr >= 0x10000 {
                    let rel_fn: ScaleformResourceRefFn = std::mem::transmute(rel_addr);
                    rel_fn(img);
                }
            }
        }
    };

    // Validate `ImagePlane` populated by `RawImage::Create` before copying pixel rows.
    let plane_ptr = match safe_read_usize((raw_img as usize).checked_add(SCALEFORM_RAW_IMAGE_PLANES_OFFSET)?) {
        Some(p) if p >= 0x10000 => p,
        _ => {
            release_raw_image(raw_img);
            return None;
        }
    };
    if !is_readable_memory(plane_ptr, std::mem::size_of::<ScaleformImagePlane>()) {
        release_raw_image(raw_img);
        return None;
    }
    let plane = std::ptr::read_unaligned(plane_ptr as *const ScaleformImagePlane);
    if plane.width != SCALEFORM_TAB_ICON_DIM
        || plane.height != SCALEFORM_TAB_ICON_DIM
        || plane.pitch < row_bytes
        || plane.pdata.is_null()
        || plane.data_size < plane.pitch.saturating_mul(dim)
    {
        log::warn!(
            "MenuBridge: unexpected Scaleform RawImage plane ({}x{}, pitch={}, size={}, pdata=0x{:X})",
            plane.width,
            plane.height,
            plane.pitch,
            plane.data_size,
            plane.pdata as usize
        );
        release_raw_image(raw_img);
        return None;
    }

    for y in 0..dim {
        let src = rgba_148.as_ptr().add(y * row_bytes);
        let dst = plane.pdata.add(y * plane.pitch);
        std::ptr::copy_nonoverlapping(src, dst, row_bytes);
    }

    let res_mem = heap_alloc_fn(
        heap_ptr as *mut c_void,
        SCALEFORM_IMAGE_RESOURCE_SIZE,
        std::ptr::null(),
    );
    if res_mem.is_null() {
        release_raw_image(raw_img);
        return None;
    }

    let res = (rt.image_resource_ctor_fn)(res_mem, icon_name, raw_img, 1);
    // `ScaleformImageResource::ctor` took its own AddRef on `raw_img`; drop our creation ref.
    release_raw_image(raw_img);

    if res.is_null() {
        return None;
    }
    Some(res)
}

/// Releases any cached custom `ScaleformImageResource` refs once `MainDialog::~MainDialog` has
/// finished detaching Scaleform's movie references, strictly outside the mutex lock and guarded
/// against a null `ScaleformTexRepositoryImp` singleton during late shutdown.
unsafe fn release_cached_custom_icons_on_ui_thread() {
    let Some(rt) = SCALEFORM_ICON_RUNTIME.get() else {
        return;
    };
    let (sel, norm) = {
        let Ok(mut cache) = CUSTOM_ICON_CACHE.lock() else {
            return;
        };
        let pair = (cache.selected_res, cache.normal_res);
        cache.selected_res = 0;
        cache.normal_res = 0;
        pair
    };
    if sel == 0 && norm == 0 {
        return;
    }
    // `ScaleformImageResource::dtor` dereferences `ScaleformTexRepositoryImp*`; skip release
    // only if the repository singleton is already torn down.
    let repo_alive = safe_read_usize(rt.tex_repo_slot)
        .map(|p| p >= 0x10000)
        .unwrap_or(false);
    if !repo_alive {
        return;
    }
    if sel != 0 {
        (rt.resource_release_fn)(sel as *mut c_void);
    }
    if norm != 0 {
        (rt.resource_release_fn)(norm as *mut c_void);
    }
}

/// Appends our tail `Appearance` `TabItem` (`0x4844`) to `CS::MainDialog`'s `TabListDataSource`
/// if not already present, and publishes `main_dialog_ptr` to `ACTIVE_MAIN_DIALOG`.
///
/// Strictly panic-free and `VirtualQuery`-guarded on every read.
unsafe fn try_append_appearance_tab_on_ui_thread(tab_bar_addr: usize, rt: &MenuHookRuntime) {
    let Some(main_dialog_addr) = tab_bar_addr.checked_sub(rt.tab_bar_offset) else {
        return;
    };
    let Some(menu_id_addr) = main_dialog_addr.checked_add(MENU_WINDOW_ID_OFFSET) else {
        return;
    };
    if safe_read_u16(menu_id_addr) != Some(MENU_ID_MAIN_DIALOG) {
        // Not `CS::MainDialog` (`0x012C`) — leave untouched.
        return;
    }

    let Some(data_source_addr) = tab_bar_addr.checked_add(rt.data_source_offset) else {
        return;
    };
    let Some((begin, count)) = read_data_source_vector_header(data_source_addr) else {
        return;
    };

    // Guard against double-appending if `FindIndexByTabId` is ever invoked twice on one `TabBar`.
    let already_present = data_source_contains_tab_id(begin, count, APPEARANCE_TAB_ID);
    if !already_present && count < MAX_SANE_TABS {
        let selected_icon = NativeIconDesc::menu_icon(rt.selected_icon_id);
        let normal_icon = NativeIconDesc::menu_icon(rt.normal_icon_id);
        let title_str = NativeTabTitleStr::for_lang(rt.lang);
        let movie_spec = NativeMovieSpecInput::empty_ingame();
        let empty_factory = NativeEmptyFactory::zeroed();

        (rt.push_back_fn)(
            data_source_addr as *mut c_void,
            APPEARANCE_TAB_ID,
            &selected_icon,
            &normal_icon,
            &title_str,
            &movie_spec,
            &empty_factory,
            std::ptr::null(),
        );

        let new_count = read_data_source_vector_header(data_source_addr)
            .map(|(_, c)| c)
            .unwrap_or(count + 1);
        let title_label = match rt.lang {
            ResolvedLang::Zh => "外观",
            ResolvedLang::En => "Appearance",
        };
        log::info!(
            "MenuBridge: appended dynamic Appearance tab (tab_id=0x{:X}, title='{}', \
             sheet_type={}, icon={}/{}, index={}, total={}) to CS::MainDialog @ 0x{:X}",
            APPEARANCE_TAB_ID,
            title_label,
            APPEARANCE_ICON_SHEET_TYPE,
            rt.selected_icon_id,
            rt.normal_icon_id,
            new_count.saturating_sub(1),
            new_count,
            main_dialog_addr
        );
    }

    ACTIVE_MAIN_DIALOG.store(main_dialog_addr, Ordering::Release);
}

unsafe fn read_data_source_vector_header(data_source_addr: usize) -> Option<(usize, usize)> {
    let begin = safe_read_usize(data_source_addr.checked_add(DATA_SOURCE_VEC_BEGIN_OFFSET)?)?;
    let end = safe_read_usize(data_source_addr.checked_add(DATA_SOURCE_VEC_END_OFFSET)?)?;
    if begin == 0 && end == 0 {
        return Some((0, 0));
    }
    if begin < 0x10000 || end < begin {
        return None;
    }
    let byte_len = end - begin;
    if (byte_len % std::mem::size_of::<usize>()) != 0 {
        return None;
    }
    let count = byte_len / std::mem::size_of::<usize>();
    if count > MAX_SANE_TABS {
        return None;
    }
    Some((begin, count))
}

unsafe fn data_source_contains_tab_id(begin: usize, count: usize, target_tab_id: i32) -> bool {
    if begin == 0 || count == 0 {
        return false;
    }
    for idx in 0..count {
        let Some(slot_addr) = begin.checked_add(idx.saturating_mul(std::mem::size_of::<usize>()))
        else {
            return false;
        };
        let Some(item_ptr) = safe_read_usize(slot_addr) else {
            return false;
        };
        let Some(id_addr) = item_ptr.checked_add(TAB_ITEM_ID_OFFSET) else {
            continue;
        };
        if safe_read_i32(id_addr) == Some(target_tab_id) {
            return true;
        }
    }
    false
}

/// Installs the clean-prologue MinHook detours (`TabBar::FindIndexByTabId`,
/// `MainDialog::~MainDialog`, and optionally `ScaleformTexRepositoryImp::LookupIcon` and
/// `MenuSE_Flush`) atomically.
///
/// Returns `(main_dialog_hooks_ok, custom_scaleform_icon_active, menu_se_active)`. If optional
/// Scaleform icon or menu SE hooks fail to attach, the two `CS::MainDialog` hooks still install
/// cleanly.
fn install_main_dialog_detours_once(
    module_base: usize,
    hooks: ResolvedMainDialogHooks,
    lang: ResolvedLang,
    custom_icon: Option<(ResolvedScaleformIconHooks, CustomScaleformIcons)>,
    menu_se: Option<ResolvedMenuSeHooks>,
) -> (bool, bool, bool) {
    if MENU_HOOK_GUARD.get().is_some() {
        let custom_active = ORIG_SCALEFORM_LOOKUP_ICON.load(Ordering::Acquire) != 0;
        let se_active = ORIG_MENU_SE_FLUSH.load(Ordering::Acquire) != 0;
        return (true, custom_active, se_active);
    }

    let find_idx_addr = module_base.saturating_add(hooks.find_index_by_tab_id_rva);
    let dtor_addr = module_base.saturating_add(hooks.main_dialog_dtor_rva);
    let push_back_addr = module_base.saturating_add(hooks.tab_list_push_back_rva);

    let mut created: Vec<usize> = Vec::with_capacity(4);
    let mut custom_icon_active = false;
    let mut menu_se_active = false;

    // 1. Optional non-fatal Scaleform custom icon hook (`ScaleformTexRepositoryImp::LookupIcon`).
    if let Some((sf_hooks, icons)) = custom_icon {
        let lookup_addr = module_base.saturating_add(sf_hooks.lookup_icon_rva);
        match unsafe {
            MinHook::create_hook(
                lookup_addr as *mut c_void,
                detour_scaleform_lookup_icon as *mut c_void,
            )
        } {
            Ok(trampoline) => {
                let raw_create_addr = module_base.saturating_add(sf_hooks.raw_image_create_rva);
                let res_ctor_addr = module_base.saturating_add(sf_hooks.image_resource_ctor_rva);
                let addref_addr = module_base.saturating_add(sf_hooks.resource_addref_rva);
                let release_addr = module_base.saturating_add(sf_hooks.resource_release_rva);
                let _ = SCALEFORM_ICON_RUNTIME.set(ScaleformIconRuntime {
                    raw_image_create_fn: unsafe { std::mem::transmute(raw_create_addr) },
                    image_resource_ctor_fn: unsafe { std::mem::transmute(res_ctor_addr) },
                    resource_addref_fn: unsafe { std::mem::transmute(addref_addr) },
                    resource_release_fn: unsafe { std::mem::transmute(release_addr) },
                    memory_heap_slot: module_base.saturating_add(sf_hooks.memory_heap_slot_rva),
                    tex_repo_slot: module_base.saturating_add(sf_hooks.tex_repo_slot_rva),
                    icons,
                });
                ORIG_SCALEFORM_LOOKUP_ICON.store(trampoline as usize, Ordering::Release);
                created.push(lookup_addr);
                custom_icon_active = true;
            }
            Err(status) => {
                log::warn!(
                    "MenuBridge: MinHook::create_hook failed for 'ScaleformTexRepositoryImp::LookupIcon': {}; falling back to native mirror icons ({}/{})",
                    status,
                    APPEARANCE_ICON_ID_SELECTED,
                    APPEARANCE_ICON_ID_NORMAL
                );
            }
        }
    }

    // 2. Optional non-fatal main-thread MenuSE flush hook (`MenuSE_Flush`).
    if let Some(se_hooks) = menu_se {
        let flush_addr = module_base.saturating_add(se_hooks.menu_se_flush_rva);
        let play_addr = module_base.saturating_add(se_hooks.play_menu_se_rva);
        match unsafe {
            MinHook::create_hook(
                flush_addr as *mut c_void,
                detour_menu_se_flush as *mut c_void,
            )
        } {
            Ok(trampoline) => {
                let _ = MENU_SE_RUNTIME.set(MenuSeRuntime {
                    play_menu_se_fn: unsafe { std::mem::transmute(play_addr) },
                });
                ORIG_MENU_SE_FLUSH.store(trampoline as usize, Ordering::Release);
                created.push(flush_addr);
                menu_se_active = true;
            }
            Err(status) => {
                log::warn!(
                    "MenuBridge: MinHook::create_hook failed for 'MenuSE_Flush': {}; menu SE will remain silent",
                    status
                );
            }
        }
    }

    let (selected_icon_id, normal_icon_id) = if custom_icon_active {
        (
            APPEARANCE_CUSTOM_ICON_ID_SELECTED,
            APPEARANCE_CUSTOM_ICON_ID_NORMAL,
        )
    } else {
        (APPEARANCE_ICON_ID_SELECTED, APPEARANCE_ICON_ID_NORMAL)
    };

    let push_back_fn: TabListPushBackFn = unsafe { std::mem::transmute(push_back_addr) };
    let _ = MENU_HOOK_RUNTIME.set(MenuHookRuntime {
        lang,
        tab_bar_offset: hooks.tab_bar_offset,
        data_source_offset: hooks.data_source_offset,
        push_back_fn,
        selected_icon_id,
        normal_icon_id,
    });

    // 3. Mandatory `CS::MainDialog` tail-append detours.
    let core_specs: [(&'static str, usize, *mut c_void, &AtomicUsize); 2] = [
        (
            "TabBar::FindIndexByTabId",
            find_idx_addr,
            detour_tab_bar_find_index_by_tab_id as *mut c_void,
            &ORIG_FIND_INDEX_BY_TAB_ID,
        ),
        (
            "MainDialog::~MainDialog",
            dtor_addr,
            detour_main_dialog_dtor as *mut c_void,
            &ORIG_MAIN_DIALOG_DTOR,
        ),
    ];

    for (name, target_addr, detour_ptr, slot) in core_specs {
        match unsafe { MinHook::create_hook(target_addr as *mut c_void, detour_ptr) } {
            Ok(trampoline) => {
                slot.store(trampoline as usize, Ordering::Release);
                created.push(target_addr);
            }
            Err(status) => {
                log::warn!(
                    "MenuBridge: MinHook::create_hook failed for '{}': {}; degrading cleanly to Ctrl+' mode",
                    name,
                    status
                );
                ORIG_SCALEFORM_LOOKUP_ICON.store(0, Ordering::Release);
                ORIG_MENU_SE_FLUSH.store(0, Ordering::Release);
                for &prev in created.iter().rev() {
                    unsafe {
                        let _ = MinHook::remove_hook(prev as *mut c_void);
                    }
                }
                return (false, false, false);
            }
        }
    }

    for &target_addr in &created {
        if let Err(status) = unsafe { MinHook::queue_enable_hook(target_addr as *mut c_void) } {
            log::warn!(
                "MenuBridge: MinHook::queue_enable_hook failed for 0x{:X}: {}; degrading cleanly",
                target_addr,
                status
            );
            ORIG_SCALEFORM_LOOKUP_ICON.store(0, Ordering::Release);
            ORIG_MENU_SE_FLUSH.store(0, Ordering::Release);
            for &prev in created.iter().rev() {
                unsafe {
                    let _ = MinHook::remove_hook(prev as *mut c_void);
                }
            }
            return (false, false, false);
        }
    }

    if let Err(status) = unsafe { MinHook::apply_queued() } {
        log::warn!(
            "MenuBridge: MinHook::apply_queued failed: {}; degrading cleanly",
            status
        );
        ORIG_SCALEFORM_LOOKUP_ICON.store(0, Ordering::Release);
        ORIG_MENU_SE_FLUSH.store(0, Ordering::Release);
        for &prev in created.iter().rev() {
            unsafe {
                let _ = MinHook::disable_hook(prev as *mut c_void);
                let _ = MinHook::remove_hook(prev as *mut c_void);
            }
        }
        return (false, false, false);
    }

    let _ = MENU_HOOK_GUARD.set(MenuHookGuard { targets: created });
    (true, custom_icon_active, menu_se_active)
}

// ============================================================================
// Lock-Free Render-Thread `MenuBridge`
// ============================================================================

/// Decoupled, non-fatal, lock-free bridge to Nightreign's live `CS::MainDialog` top tab bar.
pub struct MenuBridge {
    /// Address of the atomic holding the live `CS::MainDialog*` pointer (`&ACTIVE_MAIN_DIALOG`
    /// in production; injectable in unit tests).
    active_dialog_slot_addr: AtomicUsize,
    /// Dynamically extracted `CS::MainDialog` & `TabBar` struct offsets.
    tab_bar_offset: AtomicUsize,
    list_widget_offset: AtomicUsize,
    selected_index_offset: AtomicUsize,
    data_source_offset: AtomicUsize,
    /// True once `TabBar::FindIndexByTabId` & `MainDialog::~MainDialog` hooks are active.
    dynamic_tab_hooks_installed: AtomicBool,
    /// True when the native Scaleform `RawImage` custom icon hook (`49999`/`49998`) is active.
    custom_scaleform_icon_active: AtomicBool,
    /// True when the main-thread `MenuSE_Flush` hook is active for native UI sound playback.
    menu_se_active: AtomicBool,

    /// Optional `CSMenuManImp` live health/visibility guard (`+0x48` flags & `+0xA0` `InGameMenuCtrl*`).
    cs_menu_man_slot: AtomicUsize,
    menu_flags_offset: AtomicUsize,
    in_game_ctrl_offset: AtomicUsize,
    live_flags_probe_verified: AtomicBool,

    /// State trackers used to emit diagnostics only on state or flag transitions.
    last_logged_kind: AtomicU8,
    last_logged_tab_id: AtomicI32,
    last_logged_index: AtomicUsize,
    last_logged_raw_flags: AtomicU32,
    last_logged_in_game: AtomicU8,
    logged_read_fault: AtomicBool,
}

impl Default for MenuBridge {
    fn default() -> Self {
        Self::disabled()
    }
}

impl MenuBridge {
    /// Creates an inert bridge that always returns `NativeMenuState::Closed`.
    pub fn disabled() -> Self {
        Self {
            active_dialog_slot_addr: AtomicUsize::new(0),
            tab_bar_offset: AtomicUsize::new(0),
            list_widget_offset: AtomicUsize::new(0),
            selected_index_offset: AtomicUsize::new(0),
            data_source_offset: AtomicUsize::new(0),
            dynamic_tab_hooks_installed: AtomicBool::new(false),
            custom_scaleform_icon_active: AtomicBool::new(false),
            menu_se_active: AtomicBool::new(false),
            cs_menu_man_slot: AtomicUsize::new(0),
            menu_flags_offset: AtomicUsize::new(0),
            in_game_ctrl_offset: AtomicUsize::new(0),
            live_flags_probe_verified: AtomicBool::new(false),
            last_logged_kind: AtomicU8::new(0),
            last_logged_tab_id: AtomicI32::new(i32::MIN),
            last_logged_index: AtomicUsize::new(usize::MAX),
            last_logged_raw_flags: AtomicU32::new(RAW_FLAGS_UNINITIALIZED),
            last_logged_in_game: AtomicU8::new(0),
            logged_read_fault: AtomicBool::new(false),
        }
    }

    /// Probes `nightreign.exe`, cross-verifies all retail AOB signatures (`hits == 1`), and
    /// installs the clean-prologue `CS::MainDialog` tail-append MinHook detours for `lang`,
    /// optionally wiring native Scaleform `RawImage` icon injection when `icon_rgba` is supplied.
    ///
    /// Strictly non-fatal:
    /// - If `icon_rgba` is `None`, invalid, or any Scaleform icon AOB/hook check fails, falls
    ///   back cleanly to Nightreign's native gothic dressing-mirror pair (`40335`/`40329`).
    /// - If any `CS::MainDialog` AOB or MinHook call fails, degrades silently to
    ///   `NativeMenuState::Closed` while `Ctrl+'` standalone mode continues to work normally.
    pub fn install_for_process_with_icon(
        lang: ResolvedLang,
        icon_rgba: Option<(&[u8], u32, u32)>,
    ) -> Self {
        let bridge = Self::disabled();

        let module = unsafe {
            GetModuleHandleW(w!("nightreign.exe"))
                .or_else(|_| GetModuleHandleW(PCWSTR::null()))
        };
        let Ok(hmodule) = module else {
            log::info!(
                "MenuBridge: game module unavailable; dynamic MainDialog tab inactive (Ctrl+' active)"
            );
            return bridge;
        };

        let base = hmodule.0 as *const u8;
        let Some(sections) = (unsafe { enumerate_pe_text_sections(base) }) else {
            log::info!(
                "MenuBridge: PE .text scan unavailable; dynamic MainDialog tab inactive (Ctrl+' active)"
            );
            return bridge;
        };

        let section_slices: Vec<(usize, &[u8])> = sections
            .iter()
            .map(|sec| {
                let slice =
                    unsafe { std::slice::from_raw_parts(base.add(sec.rva), sec.virtual_size) };
                (sec.rva, slice)
            })
            .collect();

        // 1. Resolve optional CSMenuManImp (+0x48 flags & +0xA0 InGameMenuCtrl*) health guard.
        if let Some(probe) = resolve_menu_probe_across_sections(&section_slices) {
            let slot_addr = (base as usize).saturating_add(probe.cs_menu_man_slot_rva);
            bridge.cs_menu_man_slot.store(slot_addr, Ordering::Release);
            bridge
                .menu_flags_offset
                .store(probe.menu_flags_offset, Ordering::Release);
            bridge
                .in_game_ctrl_offset
                .store(probe.in_game_ctrl_offset, Ordering::Release);
            bridge
                .live_flags_probe_verified
                .store(true, Ordering::Release);
            log::info!(
                "MenuBridge: CSMenuManImp health probe verified (slot=RVA 0x{:X}, flags=+0x{:X}, in_game_ctrl=+0x{:X})",
                probe.cs_menu_man_slot_rva,
                probe.menu_flags_offset,
                probe.in_game_ctrl_offset
            );
        } else {
            log::warn!(
                "MenuBridge: CSMenuManImp health probe did not resolve uniquely; proceeding with MainDialog lifecycle checks only"
            );
        }

        // 2. Resolve & cross-verify CS::MainDialog dynamic tail-append hook targets.
        let Some(hooks) = resolve_main_dialog_hooks_across_sections(&section_slices) else {
            log::warn!(
                "MenuBridge: CS::MainDialog hook AOB cross-checks failed; degrading safely to Ctrl+' standalone mode"
            );
            return bridge;
        };

        // 3. Optionally prepare 148×148 Scaleform custom tab icons & cross-verify Scaleform AOBs.
        let custom_icon_plan = if let Some((rgba, w, h)) = icon_rgba {
            match build_scaleform_tab_icon_pair(rgba, w, h) {
                Some(icons) => match resolve_scaleform_icon_hooks_across_sections(&section_slices) {
                    Some(sf_hooks) => {
                        log::info!(
                            "MenuBridge: Scaleform custom icon hooks verified (LookupIcon=0x{:X}, \
                             RawImage::Create=0x{:X}, ResCtor=0x{:X}, AddRef=0x{:X}, Release=0x{:X}, \
                             HeapSlot=0x{:X}, TexRepoSlot=0x{:X})",
                            sf_hooks.lookup_icon_rva,
                            sf_hooks.raw_image_create_rva,
                            sf_hooks.image_resource_ctor_rva,
                            sf_hooks.resource_addref_rva,
                            sf_hooks.resource_release_rva,
                            sf_hooks.memory_heap_slot_rva,
                            sf_hooks.tex_repo_slot_rva
                        );
                        Some((sf_hooks, icons))
                    }
                    None => {
                        log::warn!(
                            "MenuBridge: Scaleform custom icon AOB cross-checks failed; falling back to native mirror icons ({}/{})",
                            APPEARANCE_ICON_ID_SELECTED,
                            APPEARANCE_ICON_ID_NORMAL
                        );
                        None
                    }
                },
                None => {
                    log::warn!(
                        "MenuBridge: supplied custom RGBA icon ({}x{}, {} bytes) invalid or empty; falling back to native mirror icons ({}/{})",
                        w,
                        h,
                        rgba.len(),
                        APPEARANCE_ICON_ID_SELECTED,
                        APPEARANCE_ICON_ID_NORMAL
                    );
                    None
                }
            }
        } else {
            None
        };

        // 4. Optionally cross-verify native MenuSE hooks (`MenuSE_Flush` & `PlayMenuSE`).
        let menu_se_plan = match resolve_menu_se_hooks_across_sections(&section_slices) {
            Some(se_hooks) => {
                log::info!(
                    "MenuBridge: MenuSE hooks verified (MenuSE_Flush=0x{:X}, PlayMenuSE=0x{:X}, \
                     PlayImmediate=0x{:X}, PendingSlot=0x{:X})",
                    se_hooks.menu_se_flush_rva,
                    se_hooks.play_menu_se_rva,
                    se_hooks.play_immediate_rva,
                    se_hooks.pending_slot_rva
                );
                Some(se_hooks)
            }
            None => {
                log::warn!(
                    "MenuBridge: MenuSE AOB cross-checks failed; menu hover/equip sounds will remain silent"
                );
                None
            }
        };

        let (hooks_ok, custom_icon_active, menu_se_active) = install_main_dialog_detours_once(
            base as usize,
            hooks,
            lang,
            custom_icon_plan,
            menu_se_plan,
        );
        if !hooks_ok {
            return bridge;
        }

        bridge.active_dialog_slot_addr.store(
            (&ACTIVE_MAIN_DIALOG as *const AtomicUsize) as usize,
            Ordering::Release,
        );
        bridge
            .tab_bar_offset
            .store(hooks.tab_bar_offset, Ordering::Release);
        bridge
            .list_widget_offset
            .store(hooks.list_widget_offset, Ordering::Release);
        bridge
            .selected_index_offset
            .store(hooks.selected_index_offset, Ordering::Release);
        bridge
            .data_source_offset
            .store(hooks.data_source_offset, Ordering::Release);
        bridge
            .dynamic_tab_hooks_installed
            .store(true, Ordering::Release);
        bridge
            .custom_scaleform_icon_active
            .store(custom_icon_active, Ordering::Release);
        bridge
            .menu_se_active
            .store(menu_se_active, Ordering::Release);

        let (sel_icon, norm_icon) = if custom_icon_active {
            (
                APPEARANCE_CUSTOM_ICON_ID_SELECTED,
                APPEARANCE_CUSTOM_ICON_ID_NORMAL,
            )
        } else {
            (APPEARANCE_ICON_ID_SELECTED, APPEARANCE_ICON_ID_NORMAL)
        };

        log::info!(
            "MenuBridge: LIVE CS::MainDialog dynamic tail-tab hooks installed! \
             FindIndexByTabId=0x{:X}, ~MainDialog=0x{:X}, PushBack=0x{:X}, \
             offsets(TabBar=+0x{:X}, ListWidget=+0x{:X}, SelIdx=+0x{:X}, DataSource=+0x{:X}), \
             tab_id=0x{:X}, lang={:?}, icon=MenuIcon({}: {}/{}, custom_scaleform={}, menu_se={})",
            hooks.find_index_by_tab_id_rva,
            hooks.main_dialog_dtor_rva,
            hooks.tab_list_push_back_rva,
            hooks.tab_bar_offset,
            hooks.list_widget_offset,
            hooks.selected_index_offset,
            hooks.data_source_offset,
            APPEARANCE_TAB_ID,
            lang,
            APPEARANCE_ICON_SHEET_TYPE,
            sel_icon,
            norm_icon,
            custom_icon_active,
            menu_se_active
        );

        bridge
    }

    /// Installs the `CS::MainDialog` dynamic tail-tab hooks using Nightreign's native gothic
    /// dressing-mirror icon fallback (`40335`/`40329`).
    pub fn install_for_process(lang: ResolvedLang) -> Self {
        Self::install_for_process_with_icon(lang, None)
    }

    /// Compatibility wrapper delegating to `install_for_process(ResolvedLang::En)`.
    pub fn probe_current_process() -> Self {
        Self::install_for_process(ResolvedLang::En)
    }

    /// Returns `true` if `CSMenuManImp`'s global pointer slot was uniquely located.
    pub fn has_resolved_singleton(&self) -> bool {
        self.cs_menu_man_slot.load(Ordering::Acquire) != 0
    }

    /// Returns `true` if `CS::MainDialog` dynamic tail-tab hooks are installed and active.
    pub fn is_dynamic_tab_active(&self) -> bool {
        self.dynamic_tab_hooks_installed.load(Ordering::Acquire)
    }

    /// Returns `true` if our native Scaleform `RawImage` custom tab icon hook (`49999`/`49998`)
    /// is installed and serving the custom Appearance icon.
    pub fn is_custom_scaleform_icon_active(&self) -> bool {
        self.custom_scaleform_icon_active.load(Ordering::Acquire)
    }

    /// Returns `true` if the main-thread `MenuSE_Flush` hook is active for native UI sound effects.
    pub fn is_menu_se_active(&self) -> bool {
        self.menu_se_active.load(Ordering::Acquire)
    }

    /// Queues Nightreign's native menu cursor-move SE (`MENU_SE_ID_CURSOR_MOVE = 0`) for playback
    /// on the main UI thread during the next `MenuSE_Flush` frame tick.
    ///
    /// Lock-free and safe to call from the DX12 render thread; silently no-ops if MenuSE hooks
    /// are not active.
    pub fn play_hover_se(&self) {
        if self.menu_se_active.load(Ordering::Acquire) {
            enqueue_pending_menu_se(&PENDING_MENU_SE, PENDING_MENU_SE_HOVER);
        }
    }

    /// Queues Nightreign's native equipment confirm SE (`MENU_SE_ID_EQUIP_CONFIRM = 100`) for
    /// playback on the main UI thread during the next `MenuSE_Flush` frame tick.
    ///
    /// Lock-free and safe to call from the DX12 render thread; takes priority over a queued hover
    /// SE within the same frame and silently no-ops if MenuSE hooks are not active.
    pub fn play_equip_se(&self) {
        if self.menu_se_active.load(Ordering::Acquire) {
            enqueue_pending_menu_se(&PENDING_MENU_SE, PENDING_MENU_SE_EQUIP);
        }
    }

    /// Lock-free, `VirtualQuery`-guarded query of Nightreign's live `CS::MainDialog` top-bar state.
    ///
    /// Safe to invoke every frame on the DX12 render thread; diagnostics are emitted on transitions only.
    pub fn query_native_menu_state(&self) -> NativeMenuState {
        if !self.dynamic_tab_hooks_installed.load(Ordering::Acquire) {
            return NativeMenuState::Closed;
        }

        let slot_ptr = self.active_dialog_slot_addr.load(Ordering::Acquire);
        if slot_ptr == 0 {
            return NativeMenuState::Closed;
        }

        let main_dialog_ptr = unsafe {
            let slot_ref = &*(slot_ptr as *const AtomicUsize);
            slot_ref.load(Ordering::Acquire)
        };

        // Optional CSMenuManImp live context (in_game + raw flags for FadeOut/modal gating).
        let flags_ctx = self.read_cs_menu_man_context();
        let (raw_flags, in_game) = flags_ctx.unwrap_or((MENU_FLAG_INGAME_TOP, true));

        let state = if main_dialog_ptr == 0 {
            NativeMenuState::Closed
        } else if let Some((flags, ig)) = flags_ctx {
            if !is_main_dialog_visible_from_flags(flags, ig) {
                NativeMenuState::Closed
            } else {
                self.read_main_dialog_selected_tab(main_dialog_ptr, flags)
            }
        } else {
            self.read_main_dialog_selected_tab(main_dialog_ptr, 0)
        };

        self.log_state_transition_if_changed(state, raw_flags, in_game, flags_ctx.is_some());
        state
    }

    fn read_cs_menu_man_context(&self) -> Option<(u32, bool)> {
        if !self.live_flags_probe_verified.load(Ordering::Acquire) {
            return None;
        }
        let slot_addr = self.cs_menu_man_slot.load(Ordering::Acquire);
        let flags_offset = self.menu_flags_offset.load(Ordering::Acquire);
        let ctrl_offset = self.in_game_ctrl_offset.load(Ordering::Acquire);
        if slot_addr == 0 || flags_offset == 0 {
            return None;
        }

        unsafe {
            let menu_man_ptr = match safe_read_usize(slot_addr) {
                Some(p) => p,
                None => {
                    self.log_read_fault_once("CSMenuManImp slot", slot_addr);
                    return None;
                }
            };
            if menu_man_ptr == 0 {
                return Some((0, false));
            }
            let flags_addr = menu_man_ptr.checked_add(flags_offset)?;
            let flags = match safe_read_u32(flags_addr) {
                Some(v) => v,
                None => {
                    self.log_read_fault_once("CSMenuManImp +flags", flags_addr);
                    return None;
                }
            };
            let in_game_ctrl = if ctrl_offset != 0 {
                menu_man_ptr
                    .checked_add(ctrl_offset)
                    .and_then(|addr| safe_read_usize(addr))
                    .unwrap_or(0)
            } else {
                0
            };
            Some((flags, in_game_ctrl != 0))
        }
    }

    fn read_main_dialog_selected_tab(
        &self,
        main_dialog_ptr: usize,
        raw_flags: u32,
    ) -> NativeMenuState {
        let tab_bar_offset = self.tab_bar_offset.load(Ordering::Acquire);
        let list_widget_offset = self.list_widget_offset.load(Ordering::Acquire);
        let selected_index_offset = self.selected_index_offset.load(Ordering::Acquire);
        let data_source_offset = self.data_source_offset.load(Ordering::Acquire);

        unsafe {
            let Some(menu_id_addr) = main_dialog_ptr.checked_add(MENU_WINDOW_ID_OFFSET) else {
                return NativeMenuState::Closed;
            };
            if safe_read_u16(menu_id_addr) != Some(MENU_ID_MAIN_DIALOG) {
                return NativeMenuState::Closed;
            }

            let Some(tab_bar_ptr) = main_dialog_ptr.checked_add(tab_bar_offset) else {
                return NativeMenuState::Closed;
            };
            let Some(sel_idx_addr) = tab_bar_ptr
                .checked_add(list_widget_offset)
                .and_then(|p| p.checked_add(selected_index_offset))
            else {
                return NativeMenuState::Closed;
            };
            let Some(selected_index_raw) = safe_read_i32(sel_idx_addr) else {
                return NativeMenuState::Closed;
            };
            if selected_index_raw < 0 {
                // MainDialog is mid-construction before `TabBar::Init` assigns initial tab.
                return NativeMenuState::Closed;
            }
            let selected_index = selected_index_raw as usize;

            let Some(data_source_ptr) = tab_bar_ptr.checked_add(data_source_offset) else {
                return NativeMenuState::Closed;
            };
            let Some((begin, total_tabs)) = read_data_source_vector_header(data_source_ptr) else {
                return NativeMenuState::Closed;
            };
            if total_tabs == 0 || selected_index >= total_tabs {
                return NativeMenuState::Closed;
            }

            let Some(item_slot_addr) =
                begin.checked_add(selected_index.saturating_mul(std::mem::size_of::<usize>()))
            else {
                return NativeMenuState::Closed;
            };
            let Some(tab_item_ptr) = safe_read_usize(item_slot_addr) else {
                return NativeMenuState::Closed;
            };
            let Some(tab_id_addr) = tab_item_ptr.checked_add(TAB_ITEM_ID_OFFSET) else {
                return NativeMenuState::Closed;
            };
            let Some(tab_id) = safe_read_i32(tab_id_addr) else {
                return NativeMenuState::Closed;
            };

            classify_main_dialog_tab(tab_id, selected_index, total_tabs, raw_flags)
        }
    }

    fn log_read_fault_once(&self, label: &str, addr: usize) {
        if !self.logged_read_fault.swap(true, Ordering::AcqRel) {
            let mut mbi = MEMORY_BASIC_INFORMATION::default();
            let queried = unsafe {
                VirtualQuery(
                    Some(addr as *const c_void),
                    &mut mbi,
                    std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            log::warn!(
                "MenuBridge: VirtualQuery rejected read of {} @ 0x{:X} (queried={}, state=0x{:X}, protect=0x{:X}, region_size=0x{:X})",
                label,
                addr,
                queried,
                mbi.State.0,
                mbi.Protect.0,
                mbi.RegionSize
            );
        }
    }

    fn log_state_transition_if_changed(
        &self,
        next: NativeMenuState,
        raw_flags: u32,
        in_game: bool,
        has_flags_ctx: bool,
    ) {
        let (next_kind, next_tab_id, next_idx) = match next {
            NativeMenuState::Closed => (0u8, -1i32, usize::MAX),
            NativeMenuState::NativeTab {
                tab_id,
                index,
                ..
            } => (1u8, tab_id, index),
            NativeMenuState::AppearanceTabActive { index, .. } => (2u8, APPEARANCE_TAB_ID, index),
        };

        let prev_kind = self.last_logged_kind.swap(next_kind, Ordering::AcqRel);
        let prev_tab = self.last_logged_tab_id.swap(next_tab_id, Ordering::AcqRel);
        let prev_idx = self.last_logged_index.swap(next_idx, Ordering::AcqRel);
        let state_changed =
            prev_kind != next_kind || prev_tab != next_tab_id || prev_idx != next_idx;

        let flags_changed = if has_flags_ctx {
            let prev_flags = self.last_logged_raw_flags.swap(raw_flags, Ordering::AcqRel);
            let next_ig: u8 = if in_game { 2 } else { 1 };
            let prev_ig = self.last_logged_in_game.swap(next_ig, Ordering::AcqRel);
            prev_flags != raw_flags || prev_ig != next_ig
        } else {
            false
        };

        if state_changed {
            log::info!(
                "MenuBridge: native menu state -> {:?} (flags=0x{:08X}, in_game={})",
                next,
                raw_flags,
                in_game
            );
        } else if flags_changed {
            log::debug!(
                "MenuBridge: raw flags=0x{:08X} (in_game={}) while {:?}",
                raw_flags,
                in_game,
                next
            );
        }
    }
}

// ============================================================================
// Pure, Unit-Testable Helpers & Bidirectional AOB Resolvers
// ============================================================================

/// Returns `true` when `CSMenuManImp`'s frame bitmask confirms `CS::MainDialog` is live & visible
/// in-game (not on title screen, not faded out, not covered by an unrelated full-screen modal).
#[inline]
pub fn is_main_dialog_visible_from_flags(flags: u32, in_game: bool) -> bool {
    if !in_game {
        return false;
    }
    (flags & (MENU_FLAGS_ESC_MENU_ANY | MENU_FLAG_WORLD_MAP)) != 0
}

/// Classifies a verified live `(tab_id, index, total_tabs)` snapshot from `CS::MainDialog`
/// into `NativeMenuState`.
#[inline]
pub fn classify_main_dialog_tab(
    tab_id: i32,
    index: usize,
    total_tabs: usize,
    raw_flags: u32,
) -> NativeMenuState {
    if tab_id == APPEARANCE_TAB_ID && (raw_flags & MENU_FLAG_WORLD_MAP) == 0 {
        NativeMenuState::AppearanceTabActive { index, total_tabs }
    } else {
        NativeMenuState::NativeTab {
            tab_id,
            index,
            total_tabs,
        }
    }
}

fn scan_unique_across_sections(sections: &[(usize, &[u8])], pattern: &str) -> Option<(usize, usize)> {
    let mut found: Option<(usize, usize)> = None;
    for (sec_idx, &(_, slice)) in sections.iter().enumerate() {
        for off in scan_aob(slice, pattern) {
            if found.is_some() {
                return None;
            }
            found = Some((sec_idx, off));
        }
    }
    found
}

fn read_bytes_at_rva<'a>(sections: &'a [(usize, &'a [u8])], rva: usize, len: usize) -> Option<&'a [u8]> {
    for &(sec_rva, slice) in sections {
        if rva >= sec_rva {
            let rel = rva - sec_rva;
            if let Some(end) = rel.checked_add(len) {
                if end <= slice.len() {
                    return Some(&slice[rel..end]);
                }
            }
        }
    }
    None
}

fn resolve_cs_menu_man_slot_across_sections(sections: &[(usize, &[u8])]) -> Option<usize> {
    let (sec_idx, off) = scan_unique_across_sections(sections, AOB_CS_MENU_MAN_STATE)?;
    let (sec_rva, slice) = sections[sec_idx];
    let target_rel = resolve_rip_rel32(
        slice,
        off.checked_add(CS_MENU_MAN_DISP_OFFSET)?,
        off.checked_add(CS_MENU_MAN_NEXT_IP_OFFSET)?,
    )?;
    sec_rva.checked_add(target_rel)
}

/// Pure, 6-point self-verifying resolver for the `CSMenuManImp` live health/flags probe.
pub fn resolve_menu_probe_across_sections(sections: &[(usize, &[u8])]) -> Option<ResolvedMenuProbe> {
    let cs_menu_man_slot_rva = resolve_cs_menu_man_slot_across_sections(sections)?;

    let (uf_sec_idx, uf_off) = scan_unique_across_sections(sections, AOB_UPDATE_MENU_FLAGS)?;
    let (uf_sec_rva, uf_slice) = sections[uf_sec_idx];
    let update_menu_flags_rva = uf_sec_rva.checked_add(uf_off)?;

    let disp_pos = uf_off.checked_add(UPDATE_MENU_FLAGS_MAP_DISP_OFFSET)?;
    let disp_end = disp_pos.checked_add(4)?;
    if disp_end > uf_slice.len() {
        return None;
    }
    let map_disp = i32::from_le_bytes(uf_slice[disp_pos..disp_end].try_into().ok()?);
    let menu_state_map_offset = usize::try_from(map_disp).ok()?;

    let lookup_call_rel =
        resolve_rel32_call(uf_slice, uf_off.checked_add(UPDATE_MENU_FLAGS_LOOKUP_E8_OFFSET)?)?;
    let lookup_from_call_rva = uf_sec_rva.checked_add(lookup_call_rel)?;

    let body_end = uf_off
        .saturating_add(UPDATE_MENU_FLAGS_BODY_SCAN_WINDOW)
        .min(uf_slice.len());
    let body_slice = &uf_slice[uf_off..body_end];
    if scan_aob(body_slice, AOB_UPDATE_MENU_FLAGS_INGAME_TOP).len() != 1 {
        return None;
    }

    let tail_hits = scan_aob(body_slice, AOB_UPDATE_MENU_FLAGS_TAIL);
    if tail_hits.len() != 1 {
        return None;
    }
    let tail_disp_pos = tail_hits[0].checked_add(UPDATE_MENU_FLAGS_CTRL_DISP_OFFSET)?;
    let tail_disp_end = tail_disp_pos.checked_add(4)?;
    if tail_disp_end > body_slice.len() {
        return None;
    }
    let ctrl_disp = i32::from_le_bytes(body_slice[tail_disp_pos..tail_disp_end].try_into().ok()?);
    let in_game_ctrl_offset = usize::try_from(ctrl_disp).ok()?;
    if in_game_ctrl_offset == 0 || (in_game_ctrl_offset % 8) != 0 {
        return None;
    }

    let (lk_sec_idx, lk_off) = scan_unique_across_sections(sections, AOB_MENU_MAP_LOOKUP)?;
    let (lk_sec_rva, _) = sections[lk_sec_idx];
    let menu_map_lookup_rva = lk_sec_rva.checked_add(lk_off)?;
    if lookup_from_call_rva != menu_map_lookup_rva {
        return None;
    }

    let (st_sec_idx, st_off) = scan_unique_across_sections(sections, AOB_MENU_FLAGS_STORE)?;
    let (st_sec_rva, st_slice) = sections[st_sec_idx];
    let menu_flags_store_rva = st_sec_rva.checked_add(st_off)?;

    let upd_call_rel =
        resolve_rel32_call(st_slice, st_off.checked_add(MENU_FLAGS_STORE_CALL_E8_OFFSET)?)?;
    let upd_from_call_rva = st_sec_rva.checked_add(upd_call_rel)?;
    if upd_from_call_rva != update_menu_flags_rva {
        return None;
    }

    let flags_disp_pos = st_off.checked_add(MENU_FLAGS_STORE_DISP8_OFFSET)?;
    let flags_disp = *st_slice.get(flags_disp_pos)? as i8;
    let menu_flags_offset = usize::try_from(flags_disp).ok()?;
    if menu_flags_offset == 0 || (menu_flags_offset % 4) != 0 {
        return None;
    }

    Some(ResolvedMenuProbe {
        cs_menu_man_slot_rva,
        update_menu_flags_rva,
        menu_map_lookup_rva,
        menu_flags_store_rva,
        menu_flags_offset,
        menu_state_map_offset,
        in_game_ctrl_offset,
    })
}

/// Matches an exact NUL-terminated UTF-16LE `IconDesc::FormatName` slice against our two
/// reserved custom Scaleform icon IDs (`MENU_MenuIcon_49999` and `MENU_MenuIcon_49998`).
#[inline]
fn match_custom_icon_name_utf16(units: &[u16]) -> Option<CustomIconVariant> {
    if units.len() < CUSTOM_ICON_NAME_SELECTED_UTF16.len() {
        return None;
    }
    let prefix = &units[..CUSTOM_ICON_NAME_SELECTED_UTF16.len()];
    if prefix == CUSTOM_ICON_NAME_SELECTED_UTF16 {
        Some(CustomIconVariant::Selected)
    } else if prefix == CUSTOM_ICON_NAME_NORMAL_UTF16 {
        Some(CustomIconVariant::Normal)
    } else {
        None
    }
}

/// Resamples an arbitrary straight-RGBA icon into Nightreign's native `148×148` straight-RGBA
/// top-bar tab icon pair:
/// - `selected_rgba` (`MENU_MenuIcon_49999`): luminous silver-ice silhouette composited over a
///   soft Nightreign moonlight-blue `(132, 168, 244)` outer aura glow.
/// - `normal_rgba` (`MENU_MenuIcon_49998`): identically positioned matte cool slate-steel
///   silhouette (`~66%` peak alpha) with a subtle `(6, 12, 30)` outer edge shadow, matching
///   unselected tab icons (`40105`/`40329`).
fn build_scaleform_tab_icon_pair(
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Option<CustomScaleformIcons> {
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return None;
    }
    let expected_len = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if rgba.len() != expected_len {
        return None;
    }

    // Locate tight non-transparent bounding box so asymmetrical icons sit centered on the tab slot.
    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    for y in 0..height {
        let row_off = (y as usize) * (width as usize) * 4;
        for x in 0..width {
            let a = rgba[row_off + (x as usize) * 4 + 3];
            if a >= 8 {
                if x < min_x {
                    min_x = x;
                }
                if y < min_y {
                    min_y = y;
                }
                if x > max_x {
                    max_x = x;
                }
                if y > max_y {
                    max_y = y;
                }
            }
        }
    }
    if min_x > max_x || min_y > max_y {
        return None;
    }

    let bbox_w = (max_x - min_x + 1) as f32;
    let bbox_h = (max_y - min_y + 1) as f32;
    let dim = SCALEFORM_TAB_ICON_DIM as usize;
    let dim_f = SCALEFORM_TAB_ICON_DIM as f32;

    // Vanilla `SB_MenuIcon_0` icons span ~96–100px centered in 148×148, leaving ~24px for glow.
    const TARGET_CORE_MAX_DIM: f32 = 100.0;
    let scale = TARGET_CORE_MAX_DIM / bbox_w.max(bbox_h);
    let dst_w = bbox_w * scale;
    let dst_h = bbox_h * scale;
    let dst_x0 = (dim_f - dst_w) * 0.5;
    let dst_y0 = (dim_f - dst_h) * 0.5;

    // Resample in premultiplied-alpha space to eliminate dark transparent-edge halos, then store
    // straight RGBA (`[f32; 4]` in `0.0..=1.0`) for both selected & normal stylization passes.
    let mut core = vec![[0.0f32; 4]; dim * dim];
    let mut core_alpha = vec![0.0f32; dim * dim];

    let sample_premul = |sx: i32, sy: i32| -> [f32; 4] {
        if sx < 0 || sy < 0 || sx >= width as i32 || sy >= height as i32 {
            return [0.0; 4];
        }
        let idx = ((sy as usize) * (width as usize) + (sx as usize)) * 4;
        let a = (rgba[idx + 3] as f32) / 255.0;
        if a <= 0.0 {
            return [0.0; 4];
        }
        let r = (rgba[idx] as f32) / 255.0;
        let g = (rgba[idx + 1] as f32) / 255.0;
        let b = (rgba[idx + 2] as f32) / 255.0;
        [r * a, g * a, b * a, a]
    };

    for dy in 0..dim {
        let src_y = ((dy as f32 + 0.5 - dst_y0) / scale) + (min_y as f32) - 0.5;
        let y0 = src_y.floor() as i32;
        let fy = src_y - (y0 as f32);
        let y1 = y0 + 1;
        for dx in 0..dim {
            let src_x = ((dx as f32 + 0.5 - dst_x0) / scale) + (min_x as f32) - 0.5;
            if src_x < (min_x as f32) - 1.0
                || src_x > (max_x as f32) + 1.0
                || src_y < (min_y as f32) - 1.0
                || src_y > (max_y as f32) + 1.0
            {
                continue;
            }
            let x0 = src_x.floor() as i32;
            let fx = src_x - (x0 as f32);
            let x1 = x0 + 1;

            let p00 = sample_premul(x0, y0);
            let p10 = sample_premul(x1, y0);
            let p01 = sample_premul(x0, y1);
            let p11 = sample_premul(x1, y1);

            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;

            let a = (p00[3] * w00 + p10[3] * w10 + p01[3] * w01 + p11[3] * w11).clamp(0.0, 1.0);
            if a <= 1e-4 {
                continue;
            }
            let pr = p00[0] * w00 + p10[0] * w10 + p01[0] * w01 + p11[0] * w11;
            let pg = p00[1] * w00 + p10[1] * w10 + p01[1] * w01 + p11[1] * w11;
            let pb = p00[2] * w00 + p10[2] * w10 + p01[2] * w01 + p11[2] * w11;

            let out_idx = dy * dim + dx;
            core[out_idx] = [
                (pr / a).clamp(0.0, 1.0),
                (pg / a).clamp(0.0, 1.0),
                (pb / a).clamp(0.0, 1.0),
                a,
            ];
            core_alpha[out_idx] = a;
        }
    }

    // 2-pass separable box blur (`radius = 6`) for smooth moonlight-blue outer halo on Selected.
    let blur_pass1 = separable_box_blur_alpha(&core_alpha, dim, 6);
    let glow_alpha_map = separable_box_blur_alpha(&blur_pass1, dim, 6);

    // Subtle `radius = 2` dark shadow map for Normal/Unselected matching `40105`/`40329`.
    let shadow_alpha_map = separable_box_blur_alpha(&core_alpha, dim, 2);

    let mut selected_rgba = vec![0u8; dim * dim * 4];
    let mut normal_rgba = vec![0u8; dim * dim * 4];

    // Straight-alpha Porter-Duff `fg OVER bg` helper returning straight RGBA u8 bytes.
    let composite_over = |fg_rgb: [f32; 3], fg_a: f32, bg_rgb: [f32; 3], bg_a: f32| -> [u8; 4] {
        let inv_fg = 1.0 - fg_a;
        let out_a = (fg_a + bg_a * inv_fg).clamp(0.0, 1.0);
        if out_a <= 1e-4 {
            return [0, 0, 0, 0];
        }
        let r = ((fg_rgb[0] * fg_a + bg_rgb[0] * bg_a * inv_fg) / out_a).clamp(0.0, 1.0);
        let g = ((fg_rgb[1] * fg_a + bg_rgb[1] * bg_a * inv_fg) / out_a).clamp(0.0, 1.0);
        let b = ((fg_rgb[2] * fg_a + bg_rgb[2] * bg_a * inv_fg) / out_a).clamp(0.0, 1.0);
        [
            (r * 255.0 + 0.5) as u8,
            (g * 255.0 + 0.5) as u8,
            (b * 255.0 + 0.5) as u8,
            (out_a * 255.0 + 0.5) as u8,
        ]
    };

    const GLOW_COLOR: [f32; 3] = [132.0 / 255.0, 168.0 / 255.0, 244.0 / 255.0];
    const SHADOW_COLOR: [f32; 3] = [6.0 / 255.0, 12.0 / 255.0, 30.0 / 255.0];

    for i in 0..(dim * dim) {
        let px = core[i];
        let base_idx = i * 4;

        // Selected: crisp lifted cool silver-white silhouette OVER moonlight-blue outer halo.
        let sel_fg = [
            (px[0] * 1.12 + (12.0 / 255.0)).clamp(0.0, 1.0),
            (px[1] * 1.14 + (14.0 / 255.0)).clamp(0.0, 1.0),
            (px[2] * 1.18 + (20.0 / 255.0)).clamp(0.0, 1.0),
        ];
        let sel_glow_a = (glow_alpha_map[i] * 0.85).clamp(0.0, 0.72);
        let sel_out = composite_over(sel_fg, px[3], GLOW_COLOR, sel_glow_a);
        selected_rgba[base_idx..base_idx + 4].copy_from_slice(&sel_out);

        // Normal: matte cool slate-steel silhouette (~66% peak alpha, matching 40105/40329)
        // with a subtle dark outer outline shadow masked to outside the core silhouette.
        let norm_fg = [
            (px[0] * 0.74).clamp(0.0, 1.0),
            (px[1] * 0.79).clamp(0.0, 1.0),
            (px[2] * 0.88).clamp(0.0, 1.0),
        ];
        let norm_fg_a = (px[3] * 0.66).clamp(0.0, 1.0);
        let norm_shadow_a = (shadow_alpha_map[i] * (1.0 - px[3]) * 0.35).clamp(0.0, 0.30);
        let norm_out = composite_over(norm_fg, norm_fg_a, SHADOW_COLOR, norm_shadow_a);
        normal_rgba[base_idx..base_idx + 4].copy_from_slice(&norm_out);
    }

    Some(CustomScaleformIcons {
        selected_rgba,
        normal_rgba,
    })
}

fn separable_box_blur_alpha(src: &[f32], dim: usize, radius: usize) -> Vec<f32> {
    let mut horiz = vec![0.0f32; dim * dim];
    let mut out = vec![0.0f32; dim * dim];
    let window = (radius * 2 + 1) as f32;

    for y in 0..dim {
        let row = y * dim;
        for x in 0..dim {
            let x0 = x.saturating_sub(radius);
            let x1 = (x + radius).min(dim - 1);
            let mut sum = 0.0f32;
            for sx in x0..=x1 {
                sum += src[row + sx];
            }
            horiz[row + x] = sum / window;
        }
    }

    for x in 0..dim {
        for y in 0..dim {
            let y0 = y.saturating_sub(radius);
            let y1 = (y + radius).min(dim - 1);
            let mut sum = 0.0f32;
            for sy in y0..=y1 {
                sum += horiz[sy * dim + x];
            }
            out[y * dim + x] = sum / window;
        }
    }

    out
}

/// Pure, 7-way cross-verifying resolver for Scaleform custom tab-icon injection hooks:
/// - `CS::ScaleformTexRepositoryImp::LookupIcon` (`0x00EB2820`, `hits == 1`)
/// - `Scaleform_SetIcon` (`0x00794FB3`, `hits == 1`) -> cross-checks `CALL LookupIcon` and both
///   `ScaleformTexRepositoryImp*` (`0x03C28D98`) loads
/// - `LookupIcon` body -> extracts `Scaleform::MemoryHeap*` (`0x0443B458`),
///   `CS::ScaleformImageResource::ctor` (`0x00EAFF50`), `Resource::AddRef` (`0x012A4400`, x2),
///   and `Resource::Release` (`0x012A4420`, x2)
/// - `Scaleform::Render::RawImage::Create` (`0x01290C90`, `hits == 1`) -> cross-checks its
///   `CMOVE` global load equals the same `Scaleform::MemoryHeap*` (`0x0443B458`).
pub fn resolve_scaleform_icon_hooks_across_sections(
    sections: &[(usize, &[u8])],
) -> Option<ResolvedScaleformIconHooks> {
    // 1. `ScaleformTexRepositoryImp::LookupIcon` (`0x00EB2820`, hits == 1).
    let (lk_sec_idx, lk_off) = scan_unique_across_sections(sections, AOB_SF_LOOKUP_ICON)?;
    let (lk_sec_rva, lk_slice) = sections[lk_sec_idx];
    let lookup_icon_rva = lk_sec_rva.checked_add(lk_off)?;

    // 2. Cross-check `Scaleform_SetIcon` (`0x00794FB3`, hits == 1) CALLs `LookupIcon` and
    //    consistently loads `ScaleformTexRepositoryImp*` (`0x03C28D98`) in both branches.
    let (si_sec_idx, si_off) = scan_unique_across_sections(sections, AOB_SF_SET_ICON_LOOKUP)?;
    let (si_sec_rva, si_slice) = sections[si_sec_idx];

    let repo_rel1 = resolve_rip_rel32(
        si_slice,
        si_off.checked_add(SF_SET_ICON_REPO_DISP1_OFFSET)?,
        si_off.checked_add(SF_SET_ICON_REPO_NEXT1_OFFSET)?,
    )?;
    let repo_rel2 = resolve_rip_rel32(
        si_slice,
        si_off.checked_add(SF_SET_ICON_REPO_DISP2_OFFSET)?,
        si_off.checked_add(SF_SET_ICON_REPO_NEXT2_OFFSET)?,
    )?;
    let tex_repo_slot_rva = si_sec_rva.checked_add(repo_rel1)?;
    if si_sec_rva.checked_add(repo_rel2)? != tex_repo_slot_rva {
        return None;
    }

    let lookup_from_set_icon_rel = resolve_rel32_call(
        si_slice,
        si_off.checked_add(SF_SET_ICON_LOOKUP_E8_OFFSET)?,
    )?;
    if si_sec_rva.checked_add(lookup_from_set_icon_rel)? != lookup_icon_rva {
        return None;
    }

    // 3. Scan `LookupIcon`'s body for the `0x98`-byte heap alloc + `ScaleformImageResource::ctor`
    //    and `Resource::AddRef` / `Resource::Release` blocks.
    let body_end = lk_off
        .saturating_add(SF_LOOKUP_ICON_BODY_SCAN_WINDOW)
        .min(lk_slice.len());
    let body_slice = &lk_slice[lk_off..body_end];

    let alloc_hits = scan_aob(body_slice, AOB_SF_LOOKUP_ALLOC_CTOR);
    if alloc_hits.len() != 1 {
        return None;
    }
    let alloc_off = lk_off.checked_add(alloc_hits[0])?;
    let heap_rel_from_lookup = resolve_rip_rel32(
        lk_slice,
        alloc_off.checked_add(SF_LOOKUP_ALLOC_HEAP_DISP_OFFSET)?,
        alloc_off.checked_add(SF_LOOKUP_ALLOC_HEAP_NEXT_IP_OFFSET)?,
    )?;
    let memory_heap_slot_rva = lk_sec_rva.checked_add(heap_rel_from_lookup)?;
    let ctor_rel = resolve_rel32_call(
        lk_slice,
        alloc_off.checked_add(SF_LOOKUP_ALLOC_CTOR_E8_OFFSET)?,
    )?;
    let image_resource_ctor_rva = lk_sec_rva.checked_add(ctor_rel)?;

    let ref_hits = scan_aob(body_slice, AOB_SF_LOOKUP_ADDREF_RELEASE);
    if ref_hits.len() != 1 {
        return None;
    }
    let ref_off = lk_off.checked_add(ref_hits[0])?;
    let addref1 = lk_sec_rva.checked_add(resolve_rel32_call(
        lk_slice,
        ref_off.checked_add(SF_LOOKUP_ADDREF1_E8_OFFSET)?,
    )?)?;
    let addref2 = lk_sec_rva.checked_add(resolve_rel32_call(
        lk_slice,
        ref_off.checked_add(SF_LOOKUP_ADDREF2_E8_OFFSET)?,
    )?)?;
    let release1 = lk_sec_rva.checked_add(resolve_rel32_call(
        lk_slice,
        ref_off.checked_add(SF_LOOKUP_RELEASE1_E8_OFFSET)?,
    )?)?;
    let release2 = lk_sec_rva.checked_add(resolve_rel32_call(
        lk_slice,
        ref_off.checked_add(SF_LOOKUP_RELEASE2_E8_OFFSET)?,
    )?)?;
    if addref1 != addref2 || release1 != release2 || addref1 == release1 {
        return None;
    }

    // 4. `Scaleform::Render::RawImage::Create` (`0x01290C90`, hits == 1) + cross-check its
    //    default `MemoryHeap*` global equals `LookupIcon`'s `memory_heap_slot_rva`.
    let (ri_sec_idx, ri_off) = scan_unique_across_sections(sections, AOB_SF_RAW_IMAGE_CREATE)?;
    let (ri_sec_rva, ri_slice) = sections[ri_sec_idx];
    let raw_image_create_rva = ri_sec_rva.checked_add(ri_off)?;

    let heap_rel_from_raw = resolve_rip_rel32(
        ri_slice,
        ri_off.checked_add(SF_RAW_IMAGE_HEAP_DISP_OFFSET)?,
        ri_off.checked_add(SF_RAW_IMAGE_HEAP_NEXT_IP_OFFSET)?,
    )?;
    if ri_sec_rva.checked_add(heap_rel_from_raw)? != memory_heap_slot_rva {
        return None;
    }

    Some(ResolvedScaleformIconHooks {
        lookup_icon_rva,
        raw_image_create_rva,
        image_resource_ctor_rva,
        resource_addref_rva: addref1,
        resource_release_rva: release1,
        memory_heap_slot_rva,
        tex_repo_slot_rva,
    })
}

/// Pure, 4-way cross-verifying resolver for main-thread native menu SE playback:
/// - `MenuSE_Flush` (`0x008701D0`, `hits == 1`)
/// - `PlayMenuSE` (`0x00870290`, `hits == 1`)
/// - `CSMenuManImp::Update` tail (`AOB_MENU_FLAGS_STORE`) -> cross-checks `CALL MenuSE_Flush` at `+0`
/// - Cross-checks shared pending-request globals (`0x039AA560` / `+4` `0x039AA564`) and
///   `MenuSE_PlayImmediate` (`0x00870840`) between `MenuSE_Flush` and `PlayMenuSE`.
pub fn resolve_menu_se_hooks_across_sections(
    sections: &[(usize, &[u8])],
) -> Option<ResolvedMenuSeHooks> {
    // 1. `MenuSE_Flush` (`0x008701D0`, hits == 1).
    let (fl_sec_idx, fl_off) = scan_unique_across_sections(sections, AOB_MENU_SE_FLUSH)?;
    let (fl_sec_rva, fl_slice) = sections[fl_sec_idx];
    let menu_se_flush_rva = fl_sec_rva.checked_add(fl_off)?;

    let pending_se_from_flush = fl_sec_rva.checked_add(resolve_rip_rel32(
        fl_slice,
        fl_off.checked_add(MENU_SE_FLUSH_PENDING_SE_DISP_OFFSET)?,
        fl_off.checked_add(MENU_SE_FLUSH_PENDING_SE_NEXT_IP_OFFSET)?,
    )?)?;
    let pending_pri_from_flush = fl_sec_rva.checked_add(resolve_rip_rel32(
        fl_slice,
        fl_off.checked_add(MENU_SE_FLUSH_PENDING_PRI_DISP_OFFSET)?,
        fl_off.checked_add(MENU_SE_FLUSH_PENDING_PRI_NEXT_IP_OFFSET)?,
    )?)?;
    if pending_pri_from_flush != pending_se_from_flush.checked_add(4)? {
        return None;
    }

    let play_imm_from_flush = fl_sec_rva.checked_add(resolve_rel32_call(
        fl_slice,
        fl_off.checked_add(MENU_SE_FLUSH_PLAY_IMM_E8_OFFSET)?,
    )?)?;

    // 2. Cross-check `CSMenuManImp::Update` (`AOB_MENU_FLAGS_STORE`) calls `MenuSE_Flush` at `+0`.
    let (st_sec_idx, st_off) = scan_unique_across_sections(sections, AOB_MENU_FLAGS_STORE)?;
    let (st_sec_rva, st_slice) = sections[st_sec_idx];
    let flush_from_update = st_sec_rva.checked_add(resolve_rel32_call(
        st_slice,
        st_off.checked_add(MENU_FLAGS_STORE_SE_FLUSH_E8_OFFSET)?,
    )?)?;
    if flush_from_update != menu_se_flush_rva {
        return None;
    }

    // 3. `PlayMenuSE` (`0x00870290`, hits == 1) + cross-check pending slot and `JMP MenuSE_PlayImmediate`.
    let (pl_sec_idx, pl_off) = scan_unique_across_sections(sections, AOB_PLAY_MENU_SE)?;
    let (pl_sec_rva, pl_slice) = sections[pl_sec_idx];
    let play_menu_se_rva = pl_sec_rva.checked_add(pl_off)?;

    let pending_pri_from_play = pl_sec_rva.checked_add(resolve_rip_rel32(
        pl_slice,
        pl_off.checked_add(PLAY_MENU_SE_PENDING_PRI_DISP_OFFSET)?,
        pl_off.checked_add(PLAY_MENU_SE_PENDING_PRI_NEXT_IP_OFFSET)?,
    )?)?;
    let pending_se_from_play = pl_sec_rva.checked_add(resolve_rip_rel32(
        pl_slice,
        pl_off.checked_add(PLAY_MENU_SE_PENDING_SE_DISP_OFFSET)?,
        pl_off.checked_add(PLAY_MENU_SE_PENDING_SE_NEXT_IP_OFFSET)?,
    )?)?;
    if pending_se_from_play != pending_se_from_flush
        || pending_pri_from_play != pending_pri_from_flush
    {
        return None;
    }

    let jmp_off = pl_off.checked_add(PLAY_MENU_SE_TAIL_JMP_IMM_OFFSET)?;
    if *pl_slice.get(jmp_off)? != 0xE9 {
        return None;
    }
    let jmp_end = jmp_off.checked_add(5)?;
    if jmp_end > pl_slice.len() {
        return None;
    }
    let jmp_disp = i32::from_le_bytes(pl_slice[jmp_off + 1..jmp_end].try_into().ok()?) as isize;
    let play_imm_from_play = usize::try_from(
        (pl_sec_rva as isize)
            .checked_add(jmp_end as isize)?
            .checked_add(jmp_disp)?,
    )
    .ok()?;
    if play_imm_from_play != play_imm_from_flush {
        return None;
    }

    Some(ResolvedMenuSeHooks {
        menu_se_flush_rva,
        play_menu_se_rva,
        play_immediate_rva: play_imm_from_flush,
        pending_slot_rva: pending_se_from_flush,
    })
}

/// Pure, self-verifying resolver for all `CS::MainDialog` dynamic tail-tab hook targets and
/// dynamically extracted struct offsets (`TabBar`, `ListWidget`, `selected_index`, `TabListDataSource`).
///
/// Enforces global `hits == 1` uniqueness on every AOB plus bidirectional `CALL`/`JMP` target
/// cross-verification across all executable `.text` sections.
pub fn resolve_main_dialog_hooks_across_sections(
    sections: &[(usize, &[u8])],
) -> Option<ResolvedMainDialogHooks> {
    // 1. TabBar::FindIndexByTabId (`0x009E4A40`, hits == 1) + extract `data_source_offset` (`0x960`).
    let (fi_sec_idx, fi_off) =
        scan_unique_across_sections(sections, AOB_TAB_BAR_FIND_INDEX_BY_TAB_ID)?;
    let (fi_sec_rva, fi_slice) = sections[fi_sec_idx];
    let find_index_by_tab_id_rva = fi_sec_rva.checked_add(fi_off)?;

    let ds_pos = fi_off.checked_add(FIND_INDEX_DATA_SOURCE_DISP_OFFSET)?;
    let ds_end = ds_pos.checked_add(4)?;
    if ds_end > fi_slice.len() {
        return None;
    }
    let ds_disp = i32::from_le_bytes(fi_slice[ds_pos..ds_end].try_into().ok()?);
    let data_source_offset = usize::try_from(ds_disp).ok()?;
    if data_source_offset == 0 || (data_source_offset % 8) != 0 {
        return None;
    }

    // 2. Cross-check `MainDialog::ctor` (`0x009E269B`) CALLs `TabBar::FindIndexByTabId`.
    let (ctor_sec_idx, ctor_off) =
        scan_unique_across_sections(sections, AOB_MAIN_DIALOG_CTOR_FIND_IDX)?;
    let (ctor_sec_rva, ctor_slice) = sections[ctor_sec_idx];
    let find_idx_from_ctor_rel = resolve_rel32_call(
        ctor_slice,
        ctor_off.checked_add(MAIN_DIALOG_CTOR_FIND_IDX_E8_OFFSET)?,
    )?;
    if ctor_sec_rva.checked_add(find_idx_from_ctor_rel)? != find_index_by_tab_id_rva {
        return None;
    }

    // 3. MainDialog::~MainDialog (`0x009E2920`, hits == 1) + extract `tab_bar_offset` (`0xDF0`)
    //    and follow `CALL TabBar::GetSelectedIndex` -> `JMP ListWidget::GetSelectedIndex`.
    let (dt_sec_idx, dt_off) = scan_unique_across_sections(sections, AOB_MAIN_DIALOG_DTOR)?;
    let (dt_sec_rva, dt_slice) = sections[dt_sec_idx];
    let main_dialog_dtor_rva = dt_sec_rva.checked_add(dt_off)?;

    let tb_pos = dt_off.checked_add(MAIN_DIALOG_DTOR_TAB_BAR_DISP_OFFSET)?;
    let tb_end = tb_pos.checked_add(4)?;
    if tb_end > dt_slice.len() {
        return None;
    }
    let tb_disp = i32::from_le_bytes(dt_slice[tb_pos..tb_end].try_into().ok()?);
    let tab_bar_offset = usize::try_from(tb_disp).ok()?;
    if tab_bar_offset == 0 || (tab_bar_offset % 8) != 0 {
        return None;
    }

    let get_sel_rel = resolve_rel32_call(
        dt_slice,
        dt_off.checked_add(MAIN_DIALOG_DTOR_GET_SEL_E8_OFFSET)?,
    )?;
    let tab_bar_get_selected_index_rva = dt_sec_rva.checked_add(get_sel_rel)?;

    // Verify `TabBar::GetSelectedIndex` (`0x009E4990`): `48 83 C1 <disp8> E9 <rel32>`
    let get_sel_bytes = read_bytes_at_rva(sections, tab_bar_get_selected_index_rva, 9)?;
    if get_sel_bytes[0] != 0x48
        || get_sel_bytes[1] != 0x83
        || get_sel_bytes[2] != 0xC1
        || get_sel_bytes[4] != 0xE9
    {
        return None;
    }
    let list_widget_offset = usize::try_from(get_sel_bytes[3] as i8).ok()?;
    if list_widget_offset == 0 || (list_widget_offset % 8) != 0 {
        return None;
    }
    let jmp_disp = i32::from_le_bytes(get_sel_bytes[5..9].try_into().ok()?) as isize;
    let lw_target_isize = (tab_bar_get_selected_index_rva as isize)
        .checked_add(9)?
        .checked_add(jmp_disp)?;
    let list_widget_get_selected_index_rva = usize::try_from(lw_target_isize).ok()?;

    // Verify `ListWidget::GetSelectedIndex` (`0x00781A50`): `8B 81 <disp32> C3`
    let lw_bytes = read_bytes_at_rva(sections, list_widget_get_selected_index_rva, 7)?;
    if lw_bytes[0] != 0x8B || lw_bytes[1] != 0x81 || lw_bytes[6] != 0xC3 {
        return None;
    }
    let sel_disp = i32::from_le_bytes(lw_bytes[2..6].try_into().ok()?);
    let selected_index_offset = usize::try_from(sel_disp).ok()?;
    if selected_index_offset == 0 || (selected_index_offset % 4) != 0 {
        return None;
    }

    // 4. TabListDataSource::PushBack (`0x008DA860`, hits == 1).
    let (pb_sec_idx, pb_off) = scan_unique_across_sections(sections, AOB_TAB_LIST_PUSH_BACK)?;
    let (pb_sec_rva, _) = sections[pb_sec_idx];
    let tab_list_push_back_rva = pb_sec_rva.checked_add(pb_off)?;

    Some(ResolvedMainDialogHooks {
        find_index_by_tab_id_rva,
        main_dialog_dtor_rva,
        tab_list_push_back_rva,
        tab_bar_get_selected_index_rva,
        list_widget_get_selected_index_rva,
        tab_bar_offset,
        list_widget_offset,
        selected_index_offset,
        data_source_offset,
    })
}

// ============================================================================
// VirtualQuery-Guarded Safe Memory Readers
// ============================================================================

/// Pure page-protection readability classifier (accepts standard data pages AND `RX`/`RWX` pages
/// while rejecting `PAGE_NOACCESS`/`PAGE_GUARD`).
#[inline]
pub fn is_page_protect_readable(protect: u32) -> bool {
    if (protect & (PAGE_NOACCESS.0 | PAGE_GUARD.0)) != 0 {
        return false;
    }
    let readable_mask = PAGE_READONLY.0
        | PAGE_READWRITE.0
        | PAGE_WRITECOPY.0
        | PAGE_EXECUTE_READ.0
        | PAGE_EXECUTE_READWRITE.0
        | PAGE_EXECUTE_WRITECOPY.0;
    (protect & readable_mask) != 0
}

unsafe fn is_readable_memory(addr: usize, len: usize) -> bool {
    if addr < 0x10000 || len == 0 {
        return false;
    }
    let Some(end_addr) = addr.checked_add(len) else {
        return false;
    };
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    let queried = VirtualQuery(
        Some(addr as *const c_void),
        &mut mbi,
        std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
    );
    if queried == 0 || mbi.State != MEM_COMMIT {
        return false;
    }
    let base = mbi.BaseAddress as usize;
    let region_end = base.saturating_add(mbi.RegionSize);
    if end_addr > region_end {
        return false;
    }
    is_page_protect_readable(mbi.Protect.0)
}

unsafe fn safe_read_usize(addr: usize) -> Option<usize> {
    if !is_readable_memory(addr, std::mem::size_of::<usize>()) {
        return None;
    }
    Some(std::ptr::read_unaligned(addr as *const usize))
}

unsafe fn safe_read_u32(addr: usize) -> Option<u32> {
    if !is_readable_memory(addr, std::mem::size_of::<u32>()) {
        return None;
    }
    Some(std::ptr::read_unaligned(addr as *const u32))
}

unsafe fn safe_read_i32(addr: usize) -> Option<i32> {
    if !is_readable_memory(addr, std::mem::size_of::<i32>()) {
        return None;
    }
    Some(std::ptr::read_unaligned(addr as *const i32))
}

unsafe fn safe_read_u16(addr: usize) -> Option<u16> {
    if !is_readable_memory(addr, std::mem::size_of::<u16>()) {
        return None;
    }
    Some(std::ptr::read_unaligned(addr as *const u16))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_menu_bridge_disabled_safely_returns_closed() {
        let bridge = MenuBridge::disabled();
        assert!(!bridge.has_resolved_singleton());
        assert!(!bridge.is_dynamic_tab_active());
        assert!(!bridge.is_custom_scaleform_icon_active());
        assert!(!bridge.is_menu_se_active());
        assert_eq!(bridge.query_native_menu_state(), NativeMenuState::Closed);
        // Safe no-op when MenuSE hooks are inactive.
        bridge.play_hover_se();
        bridge.play_equip_se();
    }

    #[test]
    fn test_menu_bridge_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<MenuBridge>();
    }

    #[test]
    fn test_native_abi_structs_exact_layout_and_values() {
        // NativeIconDesc (0x40 bytes): +0x34=0.1f, +0x38=3, +0x3C=icon_id
        let sel = NativeIconDesc::menu_icon(APPEARANCE_ICON_ID_SELECTED);
        let sel_bytes: [u8; 0x40] = unsafe { std::mem::transmute(sel) };
        assert_eq!(
            u32::from_le_bytes(sel_bytes[0x34..0x38].try_into().unwrap()),
            0x3DCC_CCCD
        );
        assert_eq!(sel_bytes[0x38], APPEARANCE_ICON_SHEET_TYPE);
        assert_eq!(
            i32::from_le_bytes(sel_bytes[0x3C..0x40].try_into().unwrap()),
            40335
        );

        let norm = NativeIconDesc::menu_icon(APPEARANCE_ICON_ID_NORMAL);
        let norm_bytes: [u8; 0x40] = unsafe { std::mem::transmute(norm) };
        assert_eq!(norm_bytes[0x38], 3);
        assert_eq!(
            i32::from_le_bytes(norm_bytes[0x3C..0x40].try_into().unwrap()),
            40329
        );

        // NativeTabTitleStr (0x40 bytes): +0x00=static_wstr, +0x10=dl_buf, +0x18=0, +0x24=2, +0x26=1, +0x27=0, +0x38=u64::MAX
        let zh = NativeTabTitleStr::for_lang(ResolvedLang::Zh);
        let zh_bytes: [u8; 0x40] = unsafe { std::mem::transmute(zh) };
        assert_eq!(
            usize::from_le_bytes(zh_bytes[0x00..0x08].try_into().unwrap()),
            TITLE_ZH_UTF16.as_ptr() as usize
        );
        assert_eq!(
            usize::from_le_bytes(zh_bytes[0x10..0x18].try_into().unwrap()),
            EMPTY_UTF16.as_ptr() as usize
        );
        assert_eq!(
            usize::from_le_bytes(zh_bytes[0x18..0x20].try_into().unwrap()),
            0
        );
        assert_eq!(
            u16::from_le_bytes(zh_bytes[0x24..0x26].try_into().unwrap()),
            2
        );
        assert_eq!(zh_bytes[0x26], 1);
        assert_eq!(zh_bytes[0x27], 0);
        assert_eq!(
            u64::from_le_bytes(zh_bytes[0x38..0x40].try_into().unwrap()),
            u64::MAX
        );

        let en = NativeTabTitleStr::for_lang(ResolvedLang::En);
        assert_eq!(en.static_wstr, TITLE_EN_UTF16.as_ptr());

        // NativeMovieSpecInput (0x10 bytes): kind=0x0B, mode=1, movie_name=NULL
        let ms = NativeMovieSpecInput::empty_ingame();
        let ms_bytes: [u8; 0x10] = unsafe { std::mem::transmute(ms) };
        assert_eq!(
            u32::from_le_bytes(ms_bytes[0x00..0x04].try_into().unwrap()),
            0x0B
        );
        assert_eq!(ms_bytes[0x04], 1);
        assert_eq!(
            usize::from_le_bytes(ms_bytes[0x08..0x10].try_into().unwrap()),
            0
        );

        // NativeEmptyFactory (0x40 bytes): +0x38 == 0
        let f = NativeEmptyFactory::zeroed();
        assert_eq!(f.raw[7], 0);
    }

    #[test]
    fn test_classify_main_dialog_tab_and_visibility_flags() {
        assert!(!is_main_dialog_visible_from_flags(0, false));
        assert!(!is_main_dialog_visible_from_flags(MENU_FLAG_SYSTEM, false));
        assert!(!is_main_dialog_visible_from_flags(0, true));
        assert!(!is_main_dialog_visible_from_flags(0x0020_0004, true));

        assert!(is_main_dialog_visible_from_flags(MENU_FLAG_INGAME_TOP, true));
        assert!(is_main_dialog_visible_from_flags(MENU_FLAG_EQUIP, true));
        assert!(is_main_dialog_visible_from_flags(MENU_FLAG_STATUS, true));
        assert!(is_main_dialog_visible_from_flags(MENU_FLAG_SYSTEM, true));
        assert!(is_main_dialog_visible_from_flags(MENU_FLAG_WORLD_MAP, true));

        // Tail Appearance tab active when selected & not on WorldMap.
        assert_eq!(
            classify_main_dialog_tab(APPEARANCE_TAB_ID, 4, 5, MENU_FLAG_INGAME_TOP),
            NativeMenuState::AppearanceTabActive {
                index: 4,
                total_tabs: 5,
            }
        );
        // Native tabs report NativeTab with exact tab_id & position.
        assert_eq!(
            classify_main_dialog_tab(1, 0, 5, MENU_FLAG_INGAME_TOP | MENU_FLAG_EQUIP),
            NativeMenuState::NativeTab {
                tab_id: 1,
                index: 0,
                total_tabs: 5,
            }
        );
        assert_eq!(
            classify_main_dialog_tab(5, 3, 5, MENU_FLAG_INGAME_TOP | MENU_FLAG_SYSTEM),
            NativeMenuState::NativeTab {
                tab_id: 5,
                index: 3,
                total_tabs: 5,
            }
        );
        // Multi-mod coexistence (e.g., 7 tabs total with Appearance at tail index 6).
        assert_eq!(
            classify_main_dialog_tab(APPEARANCE_TAB_ID, 6, 7, MENU_FLAG_INGAME_TOP),
            NativeMenuState::AppearanceTabActive {
                index: 6,
                total_tabs: 7,
            }
        );
    }

    #[test]
    fn test_live_query_reads_simulated_main_dialog_and_tab_vector() {
        #[repr(C, align(8))]
        struct FakeTabItem {
            vtable: usize,
            tab_id: i32,
            _pad: u32,
        }

        #[repr(C, align(8))]
        struct FakeMainDialog {
            _pad0: [u8; MENU_WINDOW_ID_OFFSET],
            menu_id: u16,
            _pad1: [u8; 0xDF0 - MENU_WINDOW_ID_OFFSET - 2],
            // TabBar starts at +0xDF0
            _tab_bar_hdr: [u8; 0x10],
            // ListWidget starts at TabBar + 0x10
            _lw_pad: [u8; 0xD4],
            selected_index: AtomicI32,
            _lw_tail: [u8; 0x960 - 0x10 - 0xD4 - 4],
            // TabListDataSource starts at TabBar + 0x960
            _ds_hdr: [u8; 0x10],
            vec_begin: usize,
            vec_end: usize,
            vec_cap: usize,
        }

        #[repr(C, align(8))]
        struct FakeMenuMan {
            _pad0: [u8; 0x48],
            flags: AtomicU32,
            _pad1: [u8; 0x54],
            in_game_ctrl: AtomicUsize,
        }

        let t_equip = FakeTabItem { vtable: 0, tab_id: 1, _pad: 0 };
        let t_status = FakeTabItem { vtable: 0, tab_id: 2, _pad: 0 };
        let t_relic = FakeTabItem { vtable: 0, tab_id: 3, _pad: 0 };
        let t_system = FakeTabItem { vtable: 0, tab_id: 5, _pad: 0 };
        let t_appear = FakeTabItem {
            vtable: 0,
            tab_id: APPEARANCE_TAB_ID,
            _pad: 0,
        };
        let items: [usize; 5] = [
            (&t_equip as *const FakeTabItem) as usize,
            (&t_status as *const FakeTabItem) as usize,
            (&t_relic as *const FakeTabItem) as usize,
            (&t_system as *const FakeTabItem) as usize,
            (&t_appear as *const FakeTabItem) as usize,
        ];

        let dialog = FakeMainDialog {
            _pad0: [0; MENU_WINDOW_ID_OFFSET],
            menu_id: MENU_ID_MAIN_DIALOG,
            _pad1: [0; 0xDF0 - MENU_WINDOW_ID_OFFSET - 2],
            _tab_bar_hdr: [0; 0x10],
            _lw_pad: [0; 0xD4],
            selected_index: AtomicI32::new(-1), // mid-construction sentinel
            _lw_tail: [0; 0x960 - 0x10 - 0xD4 - 4],
            _ds_hdr: [0; 0x10],
            vec_begin: items.as_ptr() as usize,
            vec_end: unsafe { items.as_ptr().add(items.len()) as usize },
            vec_cap: unsafe { items.as_ptr().add(items.len()) as usize },
        };

        let menu_man = FakeMenuMan {
            _pad0: [0; 0x48],
            flags: AtomicU32::new(MENU_FLAG_INGAME_TOP | MENU_FLAG_EQUIP),
            _pad1: [0; 0x54],
            in_game_ctrl: AtomicUsize::new(0x1234_5678),
        };
        let menu_man_slot = AtomicUsize::new((&menu_man as *const FakeMenuMan) as usize);
        let dialog_slot = AtomicUsize::new((&dialog as *const FakeMainDialog) as usize);

        let bridge = MenuBridge::disabled();
        bridge.active_dialog_slot_addr.store(
            (&dialog_slot as *const AtomicUsize) as usize,
            Ordering::Release,
        );
        bridge.tab_bar_offset.store(0xDF0, Ordering::Release);
        bridge.list_widget_offset.store(0x10, Ordering::Release);
        bridge.selected_index_offset.store(0xD4, Ordering::Release);
        bridge.data_source_offset.store(0x960, Ordering::Release);
        bridge
            .dynamic_tab_hooks_installed
            .store(true, Ordering::Release);
        bridge.cs_menu_man_slot.store(
            (&menu_man_slot as *const AtomicUsize) as usize,
            Ordering::Release,
        );
        bridge.menu_flags_offset.store(0x48, Ordering::Release);
        bridge.in_game_ctrl_offset.store(0xA0, Ordering::Release);
        bridge
            .live_flags_probe_verified
            .store(true, Ordering::Release);

        // Mid-construction (`selected_index == -1`) stays Closed safely.
        assert_eq!(bridge.query_native_menu_state(), NativeMenuState::Closed);

        // Native Equip tab selected (index 0).
        dialog.selected_index.store(0, Ordering::Release);
        assert_eq!(
            bridge.query_native_menu_state(),
            NativeMenuState::NativeTab {
                tab_id: 1,
                index: 0,
                total_tabs: 5,
            }
        );

        // Native System tab selected (index 3).
        dialog.selected_index.store(3, Ordering::Release);
        menu_man
            .flags
            .store(MENU_FLAG_INGAME_TOP | MENU_FLAG_SYSTEM, Ordering::Release);
        assert_eq!(
            bridge.query_native_menu_state(),
            NativeMenuState::NativeTab {
                tab_id: 5,
                index: 3,
                total_tabs: 5,
            }
        );

        // Tail Appearance tab selected (index 4, active_child == NULL -> bit 4 only).
        dialog.selected_index.store(4, Ordering::Release);
        menu_man.flags.store(MENU_FLAG_INGAME_TOP, Ordering::Release);
        assert_eq!(
            bridge.query_native_menu_state(),
            NativeMenuState::AppearanceTabActive {
                index: 4,
                total_tabs: 5,
            }
        );

        // Closing FadeOut (bit 4 clears before ~MainDialog runs) immediately reports Closed.
        menu_man.flags.store(0, Ordering::Release);
        assert_eq!(bridge.query_native_menu_state(), NativeMenuState::Closed);

        // Restoring bit 4 while dialog is destroyed (`dialog_slot == 0`) stays Closed.
        menu_man.flags.store(MENU_FLAG_INGAME_TOP, Ordering::Release);
        dialog_slot.store(0, Ordering::Release);
        assert_eq!(bridge.query_native_menu_state(), NativeMenuState::Closed);

        // Duplicate-append guard helper detects 0x4844 in vector.
        unsafe {
            assert!(data_source_contains_tab_id(
                items.as_ptr() as usize,
                items.len(),
                APPEARANCE_TAB_ID
            ));
            assert!(!data_source_contains_tab_id(
                items.as_ptr() as usize,
                items.len(),
                0x9999
            ));
        }
    }

    #[test]
    fn test_resolve_main_dialog_hooks_synthetic_and_tamper_rejection() {
        // Mirror exact retail RVAs for `ListWidget::GetSelectedIndex` (0x781A50),
        // `TabListDataSource::PushBack` (0x8DA860), `MainDialog::ctor` callsite (0x9E269B),
        // `MainDialog::~MainDialog` (0x9E2920), `TabBar::GetSelectedIndex` (0x9E4990),
        // and `TabBar::FindIndexByTabId` (0x9E4A40).
        let base_rva = 0x0078_1A00usize;
        let mut buf = vec![0x90u8; 0x009E_4B00 - base_rva];

        let place = |dst: &mut [u8], rva: usize, src: &[u8]| {
            let off = rva - base_rva;
            dst[off..off + src.len()].copy_from_slice(src);
        };

        // ListWidget::GetSelectedIndex @ 0x00781A50: mov eax, [rcx+0xD4]; ret
        place(&mut buf, 0x0078_1A50, &[0x8B, 0x81, 0xD4, 0x00, 0x00, 0x00, 0xC3]);

        // TabListDataSource::PushBack @ 0x008DA860
        place(
            &mut buf,
            0x008D_A860,
            &[
                0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x89, 0x6C, 0x24, 0x10, 0x48, 0x89, 0x74,
                0x24, 0x18, 0x57, 0x48, 0x83, 0xEC, 0x50, 0x49, 0x8B, 0xF9, 0x49, 0x8B, 0xF0,
                0x8B, 0xEA, 0x48, 0x8B, 0xD9, 0x4C, 0x8B, 0x05, 0xF2, 0x31, 0x35, 0x03, 0x4C,
                0x89, 0x44, 0x24, 0x40, 0xBA, 0x08, 0x00, 0x00, 0x00, 0xB9, 0x90, 0x01, 0x00,
                0x00,
            ],
        );

        // MainDialog::ctor -> FindIndexByTabId call sequence @ 0x009E269B
        place(
            &mut buf,
            0x009E_269B,
            &[
                0x8B, 0xD3, 0x49, 0x8B, 0xCE, 0xE8, 0x9B, 0x23, 0x00, 0x00, // CALL 0x009E4A40
                0x8B, 0xD8, 0x48, 0x8D, 0x4D, 0xF0, 0xE8, 0xE0, 0x24, 0xDA, 0xFF, 0x48, 0x8B,
                0xD0, 0x44, 0x8B, 0xC3, 0x49, 0x8B, 0xCE, 0xE8, 0x02, 0x24, 0x00, 0x00,
            ],
        );

        // MainDialog::~MainDialog @ 0x009E2920
        place(
            &mut buf,
            0x009E_2920,
            &[
                0x48, 0x89, 0x4C, 0x24, 0x08, 0x53, 0x55, 0x56, 0x57, 0x48, 0x83, 0xEC, 0x38,
                0x48, 0x8B, 0xF9, 0x48, 0x8D, 0x05, 0x81, 0xB5, 0x27, 0x02, 0x48, 0x89, 0x01,
                0x80, 0xB9, 0xED, 0x0D, 0x00, 0x00, 0x00, 0x74, 0x35, 0x48, 0x81, 0xC1, 0xF0,
                0x0D, 0x00, 0x00, 0xE8, 0x41, 0x20, 0x00, 0x00, // CALL 0x009E4990
            ],
        );

        // TabBar::GetSelectedIndex @ 0x009E4990: add rcx, 0x10; jmp 0x00781A50
        place(
            &mut buf,
            0x009E_4990,
            &[0x48, 0x83, 0xC1, 0x10, 0xE9, 0xB7, 0xD0, 0xD9, 0xFF],
        );

        // TabBar::FindIndexByTabId @ 0x009E4A40
        place(
            &mut buf,
            0x009E_4A40,
            &[
                0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x89, 0x74, 0x24, 0x10, 0x57, 0x48, 0x83,
                0xEC, 0x20, 0x48, 0x8D, 0xB9, 0x60, 0x09, 0x00, 0x00, 0x8B, 0xF2, 0x48, 0x8B,
                0x07, 0x48, 0x8B, 0xCF, 0x33, 0xDB,
            ],
        );

        let resolved = resolve_main_dialog_hooks_across_sections(&[(base_rva, &buf)])
            .expect("exact retail bytes must pass all MainDialog hook + CALL/JMP cross-checks");
        assert_eq!(resolved.find_index_by_tab_id_rva, 0x009E_4A40);
        assert_eq!(resolved.main_dialog_dtor_rva, 0x009E_2920);
        assert_eq!(resolved.tab_list_push_back_rva, 0x008D_A860);
        assert_eq!(resolved.tab_bar_get_selected_index_rva, 0x009E_4990);
        assert_eq!(resolved.list_widget_get_selected_index_rva, 0x0078_1A50);
        assert_eq!(resolved.tab_bar_offset, 0xDF0);
        assert_eq!(resolved.list_widget_offset, 0x10);
        assert_eq!(resolved.selected_index_offset, 0xD4);
        assert_eq!(resolved.data_source_offset, 0x960);

        // Tampering the CALL from MainDialog::ctor -> FindIndexByTabId must fail cross-check.
        let mut tampered = buf.clone();
        tampered[(0x009E_269B - base_rva) + 6] ^= 0x10;
        assert_eq!(
            resolve_main_dialog_hooks_across_sections(&[(base_rva, &tampered)]),
            None
        );

        // Tampering ListWidget::GetSelectedIndex opcode must fail cross-check.
        let mut tampered2 = buf;
        tampered2[0x0078_1A50 - base_rva] = 0x90;
        assert_eq!(
            resolve_main_dialog_hooks_across_sections(&[(base_rva, &tampered2)]),
            None
        );
    }

    #[test]
    fn test_scaleform_custom_icon_name_matcher_utf16() {
        assert_eq!(
            match_custom_icon_name_utf16(&CUSTOM_ICON_NAME_SELECTED_UTF16),
            Some(CustomIconVariant::Selected)
        );
        assert_eq!(
            match_custom_icon_name_utf16(&CUSTOM_ICON_NAME_NORMAL_UTF16),
            Some(CustomIconVariant::Normal)
        );

        let vanilla: Vec<u16> = "MENU_MenuIcon_40102\0".encode_utf16().collect();
        assert_eq!(match_custom_icon_name_utf16(&vanilla), None);

        let mirror: Vec<u16> = "MENU_MenuIcon_40335\0".encode_utf16().collect();
        assert_eq!(match_custom_icon_name_utf16(&mirror), None);

        // Extra digit (missing NUL at index 19) must not match.
        let longer: Vec<u16> = "MENU_MenuIcon_499990\0".encode_utf16().collect();
        assert_eq!(match_custom_icon_name_utf16(&longer), None);

        // Truncated slice must not match.
        assert_eq!(
            match_custom_icon_name_utf16(&CUSTOM_ICON_NAME_SELECTED_UTF16[..10]),
            None
        );
    }

    #[test]
    fn test_build_scaleform_tab_icon_pair_resampling_and_styling() {
        // Invalid dimensions, length mismatch, or fully transparent RGBA must fail cleanly.
        assert!(build_scaleform_tab_icon_pair(&[], 0, 0).is_none());
        assert!(build_scaleform_tab_icon_pair(&[0u8; 16], 4, 4).is_none());
        assert!(build_scaleform_tab_icon_pair(&[255u8; 12], 2, 2).is_none());

        // Asymmetric 128×128 straight-RGBA icon matching `appearance_icon.png` proportions.
        let mut src = vec![0u8; 128 * 128 * 4];
        for y in 44..104 {
            for x in 12..116 {
                let idx = (y * 128 + x) * 4;
                src[idx] = 188;
                src[idx + 1] = 196;
                src[idx + 2] = 210;
                src[idx + 3] = 255;
            }
        }

        let icons = build_scaleform_tab_icon_pair(&src, 128, 128)
            .expect("valid RGBA icon must generate 148x148 pair");
        let dim = SCALEFORM_TAB_ICON_DIM as usize;
        assert_eq!(icons.selected_rgba.len(), dim * dim * 4);
        assert_eq!(icons.normal_rgba.len(), dim * dim * 4);

        // Center pixel (74, 74) must be opaque luminous cool silver-white on Selected,
        // and matte ~66% alpha (~168) on Normal matching vanilla `40105`/`40329`.
        let center_off = (74 * dim + 74) * 4;
        let sel_c = &icons.selected_rgba[center_off..center_off + 4];
        let norm_c = &icons.normal_rgba[center_off..center_off + 4];
        assert_eq!(sel_c[3], 255);
        assert!(sel_c[2] >= sel_c[0] && sel_c[0] >= 210);
        assert!((165..=185).contains(&norm_c[3]), "normal alpha={}", norm_c[3]);
        assert!(sel_c[0] > norm_c[0] && sel_c[2] > norm_c[2]);

        // Halo pixel ~6px outside the core top edge (y = 38, x = 74):
        // Selected has a visible straight-alpha moonlight-blue aura (rgb > a), corners remain 0.
        let halo_off = (38 * dim + 74) * 4;
        let sel_halo = &icons.selected_rgba[halo_off..halo_off + 4];
        assert!(sel_halo[3] >= 20 && sel_halo[3] < 200, "halo={:?}", sel_halo);
        assert!(
            sel_halo[2] > sel_halo[3],
            "Scaleform expects straight (non-premultiplied) RGBA halo: {:?}",
            sel_halo
        );
        assert_eq!(&icons.selected_rgba[0..4], &[0, 0, 0, 0]);
        assert_eq!(&icons.normal_rgba[0..4], &[0, 0, 0, 0]);
    }

    #[test]
    fn test_resolve_scaleform_icon_hooks_synthetic_and_tamper_rejection() {
        // Mirror exact retail RVAs:
        // - `Scaleform_SetIcon` callsite @ 0x00794FB3
        // - `ScaleformTexRepositoryImp::LookupIcon` @ 0x00EB2820
        // - `RawImage::Create` @ 0x01290C90
        let base_rva = 0x0079_4F00usize;
        let mut buf = vec![0x90u8; 0x0129_0E00 - base_rva];

        let place = |dst: &mut [u8], rva: usize, src: &[u8]| {
            let off = rva - base_rva;
            dst[off..off + src.len()].copy_from_slice(src);
        };

        // Scaleform_SetIcon lookup block @ 0x00794FB3
        place(
            &mut buf,
            0x0079_4FB3,
            &[
                0x4C, 0x8B, 0xF8, 0x48, 0x8B, 0x0D, 0xDB, 0x3D, 0x49, 0x03, 0x48, 0x85, 0xC9,
                0x75, 0x2E, 0x48, 0x8D, 0x0D, 0x30, 0x19, 0x47, 0x03, 0xE8, 0xB2, 0xE3, 0x9B,
                0x01, 0x4C, 0x8B, 0xC8, 0x4C, 0x8D, 0x05, 0x68, 0x24, 0xB5, 0x02, 0xBA, 0xB8,
                0x00, 0x00, 0x00, 0x48, 0x8D, 0x0D, 0xEC, 0x50, 0x44, 0x02, 0xE8, 0xE7, 0x91,
                0x9B, 0x01, 0x48, 0x8B, 0x0D, 0xA8, 0x3D, 0x49, 0x03, 0x4D, 0x8B, 0xC7, 0x48,
                0x8D, 0x54, 0x24, 0x20, 0xE8, 0x23, 0xD8, 0x71, 0x00,
            ],
        );

        // ScaleformTexRepositoryImp::LookupIcon prologue @ 0x00EB2820
        place(
            &mut buf,
            0x00EB_2820,
            &[
                0x48, 0x89, 0x5C, 0x24, 0x20, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41,
                0x56, 0x41, 0x57, 0x48, 0x8D, 0x6C, 0x24, 0xD9, 0x48, 0x81, 0xEC, 0xA0, 0x00,
                0x00, 0x00, 0x48, 0x8B, 0x05, 0x25, 0x37, 0xC3, 0x02, 0x48, 0x33, 0xC4, 0x48,
                0x89, 0x45, 0x17, 0x4D, 0x8B, 0xF8, 0x4C, 0x8B, 0xF2,
            ],
        );

        // LookupIcon inner alloc + ctor @ 0x00EB2A03
        place(
            &mut buf,
            0x00EB_2A03,
            &[
                0x48, 0x8B, 0x0D, 0x4E, 0x8A, 0x58, 0x03, 0x48, 0x8B, 0x01, 0x45, 0x33, 0xC0,
                0xBA, 0x98, 0x00, 0x00, 0x00, 0xFF, 0x50, 0x50, 0x48, 0x89, 0x45, 0xBF, 0x48,
                0x85, 0xC0, 0x74, 0x1A, 0x41, 0xB9, 0x01, 0x00, 0x00, 0x00, 0x4C, 0x8B, 0x45,
                0xAF, 0x49, 0x8B, 0xD7, 0x48, 0x8B, 0xC8, 0xE8, 0x1A, 0xD5, 0xFF, 0xFF,
            ],
        );

        // LookupIcon inner AddRef/Release @ 0x00EB2A5A
        place(
            &mut buf,
            0x00EB_2A5A,
            &[
                0xE8, 0x21, 0xE1, 0xFF, 0xFF, 0x48, 0x8B, 0xCF, 0xE8, 0x99, 0x19, 0x3F, 0x00,
                0x48, 0x8B, 0xDF, 0x48, 0x89, 0x5D, 0xB7, 0x48, 0x8B, 0xCF, 0xE8, 0xAA, 0x19,
                0x3F, 0x00, 0x48, 0x8B, 0xCF, 0xE8, 0x82, 0x19, 0x3F, 0x00, 0x49, 0x89, 0x1E,
                0xC7, 0x45, 0xAB, 0x01, 0x00, 0x00, 0x00, 0x48, 0x85, 0xDB, 0x74, 0x09, 0x48,
                0x8B, 0xCB, 0xE8, 0x8B, 0x19, 0x3F, 0x00,
            ],
        );

        // Scaleform::Render::RawImage::Create @ 0x01290C90
        place(
            &mut buf,
            0x0129_0C90,
            &[
                0x48, 0x89, 0x5C, 0x24, 0x08, 0x4C, 0x89, 0x44, 0x24, 0x18, 0x89, 0x54, 0x24,
                0x10, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48,
                0x83, 0xEC, 0x30, 0x44, 0x8B, 0xE1, 0x45, 0x8B, 0xF9, 0x48, 0x8B, 0x8C, 0x24,
                0x90, 0x00, 0x00, 0x00, 0x8B, 0xC2, 0x48, 0x85, 0xC9, 0x48, 0x0F, 0x44, 0x0D,
                0x90, 0xA7, 0x1A, 0x03, 0x48, 0x89, 0x8C, 0x24, 0x90, 0x00, 0x00, 0x00,
            ],
        );

        let sf = resolve_scaleform_icon_hooks_across_sections(&[(base_rva, &buf)])
            .expect("exact retail bytes must pass all 7 Scaleform icon cross-checks");
        assert_eq!(sf.lookup_icon_rva, 0x00EB_2820);
        assert_eq!(sf.raw_image_create_rva, 0x0129_0C90);
        assert_eq!(sf.image_resource_ctor_rva, 0x00EA_FF50);
        assert_eq!(sf.resource_addref_rva, 0x012A_4400);
        assert_eq!(sf.resource_release_rva, 0x012A_4420);
        assert_eq!(sf.memory_heap_slot_rva, 0x0443_B458);
        assert_eq!(sf.tex_repo_slot_rva, 0x03C2_8D98);

        // Tampering RawImage::Create's MemoryHeap global breaks cross-check against LookupIcon.
        let mut bad_heap = buf.clone();
        bad_heap[(0x0129_0C90 - base_rva) + SF_RAW_IMAGE_HEAP_DISP_OFFSET] ^= 0x10;
        assert_eq!(
            resolve_scaleform_icon_hooks_across_sections(&[(base_rva, &bad_heap)]),
            None
        );

        // Tampering Scaleform_SetIcon's CALL LookupIcon breaks cross-check.
        let mut bad_call = buf.clone();
        bad_call[(0x0079_4FB3 - base_rva) + SF_SET_ICON_LOOKUP_E8_OFFSET + 1] ^= 0x08;
        assert_eq!(
            resolve_scaleform_icon_hooks_across_sections(&[(base_rva, &bad_call)]),
            None
        );

        // Tampering one of the two Resource::AddRef CALLs breaks consistency check.
        let mut bad_addref = buf;
        bad_addref[(0x00EB_2A5A - base_rva) + SF_LOOKUP_ADDREF2_E8_OFFSET + 1] ^= 0x04;
        assert_eq!(
            resolve_scaleform_icon_hooks_across_sections(&[(base_rva, &bad_addref)]),
            None
        );
    }

    #[test]
    fn test_menu_se_pending_queue_priority_and_request_layout() {
        let slot = AtomicU32::new(PENDING_MENU_SE_NONE);
        enqueue_pending_menu_se(&slot, PENDING_MENU_SE_HOVER);
        assert_eq!(slot.load(Ordering::Acquire), PENDING_MENU_SE_HOVER);

        // Equip confirm outranks hover within the same frame.
        enqueue_pending_menu_se(&slot, PENDING_MENU_SE_EQUIP);
        assert_eq!(slot.load(Ordering::Acquire), PENDING_MENU_SE_EQUIP);

        // Subsequent hover in the same frame must not downgrade equip confirm.
        enqueue_pending_menu_se(&slot, PENDING_MENU_SE_HOVER);
        assert_eq!(slot.load(Ordering::Acquire), PENDING_MENU_SE_EQUIP);

        let drained = slot.swap(PENDING_MENU_SE_NONE, Ordering::AcqRel);
        assert_eq!(drained, PENDING_MENU_SE_EQUIP);
        assert_eq!(slot.load(Ordering::Acquire), PENDING_MENU_SE_NONE);

        let hover_req = NativeMenuSeRequest::from_pending_code(PENDING_MENU_SE_HOVER)
            .expect("hover request");
        assert_eq!(hover_req.se_id, MENU_SE_ID_CURSOR_MOVE as i32);
        assert_eq!(hover_req.priority, 0);
        assert_eq!(hover_req.channel, 1);
        assert_eq!(hover_req.debug_tag, EMPTY_UTF16.as_ptr());

        let equip_req = NativeMenuSeRequest::from_pending_code(PENDING_MENU_SE_EQUIP)
            .expect("equip request");
        assert_eq!(equip_req.se_id, MENU_SE_ID_EQUIP_CONFIRM as i32);
        assert_eq!(equip_req.priority, 2);
        assert_eq!(equip_req.channel, 1);
        assert_eq!(equip_req.debug_tag, EMPTY_UTF16.as_ptr());

        assert!(NativeMenuSeRequest::from_pending_code(PENDING_MENU_SE_NONE).is_none());
    }

    #[test]
    fn test_resolve_menu_se_hooks_synthetic_and_tamper_rejection() {
        // Mirror exact retail RVAs:
        // - `CSMenuManImp::Update` tail @ 0x007B61BA
        // - `MenuSE_Flush` @ 0x008701D0
        // - `PlayMenuSE` @ 0x00870290
        let base_rva = 0x007B_6100usize;
        let mut buf = vec![0x90u8; 0x0087_0400 - base_rva];

        let place = |dst: &mut [u8], rva: usize, src: &[u8]| {
            let off = rva - base_rva;
            dst[off..off + src.len()].copy_from_slice(src);
        };

        // CSMenuManImp::Update tail @ 0x007B61BA
        place(
            &mut buf,
            0x007B_61BA,
            &[
                0xE8, 0x11, 0xA0, 0x0B, 0x00, 0x48, 0x8B, 0xCB, 0xE8, 0x29, 0xF7, 0xFF, 0xFF,
                0x89, 0x43, 0x48, 0x48, 0x83, 0xC4, 0x30, 0x41, 0x5F, 0x41, 0x5E, 0x41, 0x5C,
                0x5F, 0x5E, 0x5B, 0x5D, 0xC3,
            ],
        );

        // MenuSE_Flush @ 0x008701D0
        place(
            &mut buf,
            0x0087_01D0,
            &[
                0x40, 0x53, 0x48, 0x83, 0xEC, 0x40, 0x8B, 0x0D, 0x84, 0xA3, 0x13, 0x03, 0x48,
                0x8D, 0x1D, 0xC5, 0xCC, 0xA7, 0x02, 0x85, 0xC9, 0x78, 0x2C, 0x8B, 0x05, 0x77,
                0xA3, 0x13, 0x03, 0x39, 0x05, 0x89, 0xA3, 0x13, 0x03, 0x7F, 0x78, 0x39, 0x0D,
                0x7D, 0xA3, 0x13, 0x03, 0x74, 0x70, 0xE8, 0xDE, 0x02, 0x00, 0x00, 0x8B, 0x15,
                0x58, 0xA3, 0x13, 0x03, 0x8B, 0x0D, 0x5A, 0xA3, 0x13, 0x03, 0xE8, 0x2D, 0x06,
                0x00, 0x00,
            ],
        );

        // PlayMenuSE @ 0x00870290 (full 136 bytes including tail JMP 0x00870840 at +131)
        place(
            &mut buf,
            0x0087_0290,
            &[
                0x40, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x8B, 0x11, 0x48, 0x8B, 0xD9, 0x85, 0xD2,
                0x78, 0x79, 0x8B, 0x41, 0x08, 0x83, 0xF8, 0xFF, 0x74, 0x71, 0x83, 0xF8, 0x07,
                0x75, 0x11, 0xE8, 0x2F, 0x02, 0x00, 0x00, 0x8B, 0x0B, 0x48, 0x83, 0xC4, 0x20,
                0x5B, 0xE9, 0x63, 0x06, 0x00, 0x00, 0x83, 0xF8, 0x05, 0x75, 0x15, 0x8B, 0xC8,
                0xE8, 0x67, 0x04, 0x00, 0x00, 0x84, 0xC0, 0x74, 0x4B, 0x48, 0x83, 0xC4, 0x20,
                0x5B, 0xE9, 0x09, 0x02, 0x00, 0x00, 0x83, 0xF8, 0x01, 0x75, 0x28, 0x8B, 0x41,
                0x04, 0x39, 0x05, 0x7F, 0xA2, 0x13, 0x03, 0x7F, 0x31, 0x0F, 0x10, 0x01, 0x0F,
                0x11, 0x05, 0x6F, 0xA2, 0x13, 0x03, 0xF2, 0x0F, 0x10, 0x49, 0x10, 0xF2, 0x0F,
                0x11, 0x0D, 0x72, 0xA2, 0x13, 0x03, 0x48, 0x83, 0xC4, 0x20, 0x5B, 0xC3, 0xE8,
                0xD7, 0x01, 0x00, 0x00, 0x8B, 0x13, 0x8B, 0x4B, 0x08, 0x48, 0x83, 0xC4, 0x20,
                0x5B, 0xE9, 0x28, 0x05, 0x00, 0x00,
            ],
        );

        let se = resolve_menu_se_hooks_across_sections(&[(base_rva, &buf)])
            .expect("exact retail bytes must pass all MenuSE cross-checks");
        assert_eq!(se.menu_se_flush_rva, 0x0087_01D0);
        assert_eq!(se.play_menu_se_rva, 0x0087_0290);
        assert_eq!(se.play_immediate_rva, 0x0087_0840);
        assert_eq!(se.pending_slot_rva, 0x039A_A560);

        // Tampering CSMenuManImp::Update's CALL MenuSE_Flush breaks cross-check.
        let mut bad_call = buf.clone();
        bad_call[(0x007B_61BA - base_rva) + 1] ^= 0x10;
        assert_eq!(
            resolve_menu_se_hooks_across_sections(&[(base_rva, &bad_call)]),
            None
        );

        // Tampering PlayMenuSE's pending slot disp breaks cross-check against MenuSE_Flush.
        let mut bad_slot = buf.clone();
        bad_slot[(0x0087_0290 - base_rva) + PLAY_MENU_SE_PENDING_SE_DISP_OFFSET] ^= 0x08;
        assert_eq!(
            resolve_menu_se_hooks_across_sections(&[(base_rva, &bad_slot)]),
            None
        );

        // Tampering PlayMenuSE's tail JMP MenuSE_PlayImmediate breaks cross-check.
        let mut bad_jmp = buf;
        bad_jmp[(0x0087_0290 - base_rva) + PLAY_MENU_SE_TAIL_JMP_IMM_OFFSET + 1] ^= 0x04;
        assert_eq!(
            resolve_menu_se_hooks_across_sections(&[(base_rva, &bad_jmp)]),
            None
        );
    }

    #[test]
    fn test_page_protect_readability_accepts_rwx_and_rejects_guard_or_noaccess() {
        assert!(is_page_protect_readable(PAGE_READONLY.0));
        assert!(is_page_protect_readable(PAGE_READWRITE.0));
        assert!(is_page_protect_readable(PAGE_WRITECOPY.0));
        assert!(is_page_protect_readable(PAGE_EXECUTE_READ.0));
        assert!(is_page_protect_readable(PAGE_EXECUTE_READWRITE.0));
        assert!(is_page_protect_readable(PAGE_EXECUTE_WRITECOPY.0));

        assert!(!is_page_protect_readable(PAGE_NOACCESS.0));
        assert!(!is_page_protect_readable(PAGE_READWRITE.0 | PAGE_GUARD.0));
        assert!(!is_page_protect_readable(
            PAGE_EXECUTE_READWRITE.0 | PAGE_GUARD.0
        ));
        assert!(!is_page_protect_readable(0));
    }

    #[test]
    #[ignore = "reads local retail nightreign.exe (118 MB, read-only) to prove hits == 1"]
    fn test_retail_nightreign_exe_main_dialog_and_menu_probe_live() {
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

        let probe = resolve_menu_probe_across_sections(&text_sections)
            .expect("all 6 CSMenuManImp AOBs + CALL cross-checks must succeed on retail exe");
        assert_eq!(probe.cs_menu_man_slot_rva, 0x03C1_49D8);
        assert_eq!(probe.update_menu_flags_rva, 0x007B_58F0);
        assert_eq!(probe.menu_map_lookup_rva, 0x007B_7710);
        assert_eq!(probe.menu_flags_store_rva, 0x007B_61BA);
        assert_eq!(probe.menu_flags_offset, 0x48);
        assert_eq!(probe.menu_state_map_offset, 0xB0);
        assert_eq!(probe.in_game_ctrl_offset, 0xA0);

        let hooks = resolve_main_dialog_hooks_across_sections(&text_sections)
            .expect("all CS::MainDialog hook AOBs + CALL/JMP cross-checks must succeed on retail exe");
        assert_eq!(hooks.find_index_by_tab_id_rva, 0x009E_4A40);
        assert_eq!(hooks.main_dialog_dtor_rva, 0x009E_2920);
        assert_eq!(hooks.tab_list_push_back_rva, 0x008D_A860);
        assert_eq!(hooks.tab_bar_get_selected_index_rva, 0x009E_4990);
        assert_eq!(hooks.list_widget_get_selected_index_rva, 0x0078_1A50);
        assert_eq!(hooks.tab_bar_offset, 0xDF0);
        assert_eq!(hooks.list_widget_offset, 0x10);
        assert_eq!(hooks.selected_index_offset, 0xD4);
        assert_eq!(hooks.data_source_offset, 0x960);

        let sf = resolve_scaleform_icon_hooks_across_sections(&text_sections)
            .expect("all 5 Scaleform icon AOBs + 7-way cross-checks must succeed on retail exe");
        assert_eq!(sf.lookup_icon_rva, 0x00EB_2820);
        assert_eq!(sf.raw_image_create_rva, 0x0129_0C90);
        assert_eq!(sf.image_resource_ctor_rva, 0x00EA_FF50);
        assert_eq!(sf.resource_addref_rva, 0x012A_4400);
        assert_eq!(sf.resource_release_rva, 0x012A_4420);
        assert_eq!(sf.memory_heap_slot_rva, 0x0443_B458);
        assert_eq!(sf.tex_repo_slot_rva, 0x03C2_8D98);

        let se = resolve_menu_se_hooks_across_sections(&text_sections)
            .expect("all MenuSE AOBs + 4-way cross-checks must succeed on retail exe");
        assert_eq!(se.menu_se_flush_rva, 0x0087_01D0);
        assert_eq!(se.play_menu_se_rva, 0x0087_0290);
        assert_eq!(se.play_immediate_rva, 0x0087_0840);
        assert_eq!(se.pending_slot_rva, 0x039A_A560);
    }
}
