use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};

use serde::{Deserialize, Serialize};

use crate::discovery::{SkinEntry, SkinFeelConfig};

const HERO_ID_UNSET: u32 = u32::MAX;
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveOverride {
    pub part_id: u16,
    pub hide_vanilla_head: bool,
    pub feel: SkinFeelConfig,
}

impl ActiveOverride {
    pub const fn new(part_id: u16, hide_vanilla_head: bool) -> Self {
        Self {
            part_id,
            hide_vanilla_head,
            feel: SkinFeelConfig {
                sound_profile: crate::discovery::SoundProfile::Inherit,
                blood_vfx: crate::discovery::BloodVfx::Inherit,
                suppress_ceramics: false,
                footprint_decal: crate::discovery::FootprintDecal::Inherit,
            },
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedStateV1 {
    schema_version: u32,
    hero_skins: BTreeMap<String, u16>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum PersistedStateCompat {
    V1(PersistedStateV1),
    Flat(BTreeMap<String, u16>),
}

pub struct WardrobeState {
    skins: RwLock<Vec<SkinEntry>>,
    selections: RwLock<BTreeMap<u32, u16>>,
    revision: AtomicU64,
    current_hero_id: AtomicU32,
    state_path: PathBuf,
    persist_lock: Mutex<()>,
}

impl WardrobeState {
    pub fn new(skins: Vec<SkinEntry>, state_path: PathBuf) -> Self {
        let initial_selections = load_persisted_selections(&state_path);
        Self {
            skins: RwLock::new(skins),
            selections: RwLock::new(initial_selections),
            revision: AtomicU64::new(0),
            current_hero_id: AtomicU32::new(HERO_ID_UNSET),
            state_path,
            persist_lock: Mutex::new(()),
        }
    }

    pub fn skins(&self) -> Vec<SkinEntry> {
        self.skins
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn current_hero_id(&self) -> Option<u32> {
        let raw = self.current_hero_id.load(Ordering::Acquire);
        if raw == HERO_ID_UNSET {
            None
        } else {
            Some(raw)
        }
    }

    pub fn set_current_hero_id(&self, hero_id: u32) {
        if hero_id != HERO_ID_UNSET {
            self.current_hero_id.store(hero_id, Ordering::Release);
        }
    }

    pub fn selected_part_id(&self, hero_id: u32) -> Option<u16> {
        self.selections
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&hero_id)
            .copied()
    }

    pub fn select_skin(&self, hero_id: u32, part_id: Option<u16>) -> u64 {
        {
            let mut guard = self.selections.write().unwrap_or_else(|e| e.into_inner());
            match part_id {
                Some(pid) => {
                    guard.insert(hero_id, pid);
                }
                None => {
                    guard.remove(&hero_id);
                }
            }
        }

        let new_rev = self.revision.fetch_add(1, Ordering::AcqRel) + 1;
        self.persist_atomically();
        new_rev
    }

    pub fn resolve_effective_override(&self, hero_id: u32) -> Option<ActiveOverride> {
        let part_id = self.selected_part_id(hero_id)?;
        let skins = self.skins.read().unwrap_or_else(|e| e.into_inner());
        let entry = skins.iter().find(|s| s.part_id == part_id)?;

        // Anti-invisibility safety guard: verify the physical BD partsbnd exists on disk
        // before allowing the engine hooks to redirect part names to this part_id.
        if !entry.has_bd_partsbnd_on_disk() {
            return None;
        }

        Some(ActiveOverride {
            part_id: entry.part_id,
            hide_vanilla_head: entry.hide_vanilla_head,
            feel: entry.feel,
        })
    }

    pub fn cycle_next(&self, hero_id: u32) -> Option<u16> {
        let available_ids: Vec<u16> = {
            let skins = self.skins.read().unwrap_or_else(|e| e.into_inner());
            skins
                .iter()
                .filter(|s| s.has_bd_partsbnd_on_disk())
                .map(|s| s.part_id)
                .collect()
        };

        let next = if available_ids.is_empty() {
            None
        } else {
            match self.selected_part_id(hero_id) {
                None => Some(available_ids[0]),
                Some(current) => match available_ids.iter().position(|&id| id == current) {
                    Some(idx) if idx + 1 < available_ids.len() => Some(available_ids[idx + 1]),
                    Some(_) => None,
                    None => Some(available_ids[0]),
                },
            }
        };

        self.select_skin(hero_id, next);
        next
    }

    pub fn reset_vanilla(&self, hero_id: u32) -> u64 {
        self.select_skin(hero_id, None)
    }

    fn persist_atomically(&self) {
        let _persist_guard = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
        let snapshot: BTreeMap<String, u16> = {
            let guard = self.selections.read().unwrap_or_else(|e| e.into_inner());
            guard
                .iter()
                .map(|(&hero_id, &part_id)| (hero_id.to_string(), part_id))
                .collect()
        };

        let payload = PersistedStateV1 {
            schema_version: 1,
            hero_skins: snapshot,
        };

        let Ok(json) = serde_json::to_string_pretty(&payload) else {
            log::warn!("Failed to serialize wardrobe state to JSON");
            return;
        };

        if let Some(parent) = self.state_path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Err(err) = fs::create_dir_all(parent) {
                    log::warn!(
                        "Failed to create state parent directory '{}': {}",
                        parent.display(),
                        err
                    );
                    return;
                }
            }
        }

        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let file_name = self
            .state_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("state.json");
        let tmp_path = self
            .state_path
            .with_file_name(format!(".{file_name}.tmp.{pid}.{seq}"));

        let write_result = (|| -> std::io::Result<()> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            log::warn!(
                "Failed to write temporary state file '{}': {}",
                tmp_path.display(),
                err
            );
            let _ = fs::remove_file(&tmp_path);
            return;
        }

        if let Err(err) = fs::rename(&tmp_path, &self.state_path) {
            log::warn!(
                "Failed to atomically replace '{}' from '{}': {}",
                self.state_path.display(),
                tmp_path.display(),
                err
            );
            let _ = fs::remove_file(&tmp_path);
        }
    }
}

fn load_persisted_selections(state_path: &Path) -> BTreeMap<u32, u16> {
    let raw = match fs::read_to_string(state_path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return BTreeMap::new(),
        Err(err) => {
            log::warn!(
                "Unable to read persisted state '{}': {}; starting fresh",
                state_path.display(),
                err
            );
            return BTreeMap::new();
        }
    };

    let stripped = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
    let parsed: PersistedStateCompat = match serde_json::from_str(stripped) {
        Ok(data) => data,
        Err(err) => {
            log::warn!(
                "Ignoring corrupt state JSON '{}': {}",
                state_path.display(),
                err
            );
            return BTreeMap::new();
        }
    };

    let string_map = match parsed {
        PersistedStateCompat::V1(v1) => v1.hero_skins,
        PersistedStateCompat::Flat(flat) => flat,
    };

    let mut out = BTreeMap::new();
    for (k, part_id) in string_map {
        if let Ok(hero_id) = k.parse::<u32>() {
            if part_id > 0 && part_id <= 9999 {
                out.insert(hero_id, part_id);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::SkinRarity;
    use tempfile::tempdir;

    fn make_skin(root: &Path, id: &str, part_id: u16, create_partsbnd: bool) -> SkinEntry {
        let pkg_dir = root.join(id);
        fs::create_dir_all(&pkg_dir).unwrap();
        if create_partsbnd {
            let parts = pkg_dir.join("parts");
            fs::create_dir_all(&parts).unwrap();
            fs::write(parts.join(format!("bd_m_{part_id:04}.partsbnd.dcx")), b"stub").unwrap();
        }
        SkinEntry {
            id: id.to_string(),
            part_id,
            name: id.to_string(),
            name_zh: None,
            package_dir: pkg_dir,
            icon_path: None,
            portrait_path: None,
            backdrop_path: None,
            origin_logo_path: None,
            hide_vanilla_head: true,
            rarity: SkinRarity::Gold,
            feel: SkinFeelConfig::default(),
        }
    }

    #[test]
    fn test_wardrobe_state_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<WardrobeState>();
    }

    #[test]
    fn test_stale_state_json_uninstalled_skin_falls_back_to_vanilla() {
        let root = tempdir().unwrap();
        let state_path = root.path().join("state.json");

        // Persist a stale state mapping Duchess (5030) -> 4045.
        fs::write(
            &state_path,
            r#"{"schema_version":1,"hero_skins":{"5030":4045}}"#,
        )
        .unwrap();

        // Case 1: Skin package completely removed from discovered skins.
        let state_missing_pkg = WardrobeState::new(Vec::new(), state_path.clone());
        assert_eq!(state_missing_pkg.selected_part_id(5030), Some(4045));
        assert_eq!(state_missing_pkg.resolve_effective_override(5030), None);

        // Case 2: Skin entry exists, but physical bd_m_4045.partsbnd.dcx is missing on disk.
        let skin_without_file = make_skin(root.path(), "leva_missing_bd", 4045, false);
        let state_missing_file = WardrobeState::new(vec![skin_without_file], state_path.clone());
        assert_eq!(state_missing_file.resolve_effective_override(5030), None);

        // Case 3: Skin file exists at load time, then gets deleted mid-session -> still falls back safely!
        let skin_present = make_skin(root.path(), "leva_present", 4045, true);
        let bd_file = skin_present.bd_partsbnd_path();
        let state_live = WardrobeState::new(vec![skin_present], state_path);
        assert_eq!(
            state_live.resolve_effective_override(5030),
            Some(ActiveOverride::new(4045, true))
        );
        fs::remove_file(&bd_file).unwrap();
        assert_eq!(state_live.resolve_effective_override(5030), None);
    }

    #[test]
    fn test_select_cycle_and_persist_roundtrip() {
        let root = tempdir().unwrap();
        let state_path = root.path().join("state.json");

        // Corrupt existing state.json must be ignored gracefully without panicking.
        fs::write(&state_path, b"{ not valid json").unwrap();

        let s1 = make_skin(root.path(), "leva", 4045, true);
        let s2 = make_skin(root.path(), "klukai", 4102, true);
        let s3_uninstalled = make_skin(root.path(), "ghost", 4199, false);

        let state = WardrobeState::new(vec![s1.clone(), s2.clone(), s3_uninstalled], state_path.clone());
        assert_eq!(state.current_hero_id(), None);
        state.set_current_hero_id(5030);
        assert_eq!(state.current_hero_id(), Some(5030));
        assert_eq!(state.skins().len(), 3);
        assert_eq!(state.revision(), 0);

        // Cycle: None -> 4045 -> 4102 (skips 4199 missing on disk) -> None.
        assert_eq!(state.cycle_next(5030), Some(4045));
        assert_eq!(state.revision(), 1);
        assert_eq!(
            state.resolve_effective_override(5030),
            Some(ActiveOverride::new(4045, true))
        );

        assert_eq!(state.cycle_next(5030), Some(4102));
        assert_eq!(state.revision(), 2);
        assert_eq!(state.selected_part_id(5030), Some(4102));

        // Reload from disk to verify atomic persistence round-trip.
        let reloaded = WardrobeState::new(vec![s1.clone(), s2.clone()], state_path.clone());
        assert_eq!(reloaded.selected_part_id(5030), Some(4102));
        assert_eq!(
            reloaded.resolve_effective_override(5030),
            Some(ActiveOverride::new(4102, true))
        );

        // Continuing cycle from 4102 wraps cleanly to vanilla None.
        assert_eq!(state.cycle_next(5030), None);
        assert_eq!(state.revision(), 3);
        assert_eq!(state.selected_part_id(5030), None);

        // Select explicitly and reset via reset_vanilla.
        let rev = state.select_skin(5030, Some(4045));
        assert_eq!(rev, 4);
        let rev_reset = state.reset_vanilla(5030);
        assert_eq!(rev_reset, 5);
        assert_eq!(state.selected_part_id(5030), None);

        // Verify persisted state reflects vanilla reset after reload.
        let reloaded_after_reset = WardrobeState::new(vec![s1, s2], state_path);
        assert_eq!(reloaded_after_reset.selected_part_id(5030), None);
    }

    #[test]
    fn test_resolve_effective_override_propagates_skin_feel_config() {
        use crate::discovery::{BloodVfx, FootprintDecal, SoundProfile};

        let root = tempdir().unwrap();
        let state_path = root.path().join("state.json");
        let mut leva = make_skin(root.path(), "leva", 4045, true);
        leva.feel = SkinFeelConfig {
            sound_profile: SoundProfile::DuchessDarknessHeels,
            blood_vfx: BloodVfx::Blue,
            suppress_ceramics: true,
            footprint_decal: FootprintDecal::FeminineBoot,
        };

        let state = WardrobeState::new(vec![leva], state_path);
        state.select_skin(5050, Some(4045));

        let ov = state
            .resolve_effective_override(5050)
            .expect("override should resolve");
        assert_eq!(ov.part_id, 4045);
        assert!(ov.hide_vanilla_head);
        assert_eq!(ov.feel.sound_profile, SoundProfile::DuchessDarknessHeels);
        assert_eq!(ov.feel.blood_vfx, BloodVfx::Blue);
        assert!(ov.feel.suppress_ceramics);
        assert_eq!(ov.feel.footprint_decal, FootprintDecal::FeminineBoot);
    }
}
