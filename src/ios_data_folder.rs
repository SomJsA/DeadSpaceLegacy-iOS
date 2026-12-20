/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
//! Versioned directories exchanged with the iOS Files app. Restore publishes a
//! new active generation only after checking every member of the folder.
use crate::ios_launcher_storage::{self as resources, LaunchResource};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const STATE: &str = "active-data.json";
const GENERATIONS: &str = "data-generations";
const SANDBOX: &str = "touchHLE_sandbox/com.ea.deadspace.bv";
const MANIFEST: &str = "deadspace-data.json";
const HOST_SETTINGS: &str = "Host Settings.json";
const SIGNATURE: &str = "dead-space-mobile-ios-data";
const MAX_MANIFEST: u64 = 8 * 1024 * 1024;

pub(crate) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
pub(crate) struct HostPreferences {
    pub fps: i32,
    pub tier: i32,
    pub text_layers: u32,
    pub advanced_lighting: u32,
    pub hd_language: u32,
    pub show_fps: u32,
    pub resolution_mode: u32,
    pub render_scale: u32,
    pub msaa_samples: u32,
    pub anisotropy: u32,
    pub supersample: u32,
}

// These sentinels are in-memory only. An old snapshot without language data
// must not silently replace an explicit language on the receiving device.
const AUTO_LANGUAGE: u32 = u32::MAX;
const KEEP_LANGUAGE: u32 = u32::MAX - 1;

impl Default for HostPreferences {
    fn default() -> Self {
        Self { fps: 60, tier: 0, text_layers: 7, advanced_lighting: 1, hd_language: AUTO_LANGUAGE, show_fps: 0, resolution_mode: 0, render_scale: 2, msaa_samples: 1, anisotropy: 1, supersample: 100 }
    }
}

impl HostPreferences {
    fn encode(self) -> Value {
        let mut data = json!({
            "fps": self.fps,
            "tier": self.tier,
            "text_layers": self.text_layers,
            "advanced_lighting": self.advanced_lighting != 0,
            "show_fps": self.show_fps != 0,
            "resolution_mode": self.resolution_mode,
            "render_scale": self.render_scale,
            "supersample": self.supersample,
            "msaa_samples": self.msaa_samples,
            "anisotropy": self.anisotropy,
        });
        match self.hd_language {
            AUTO_LANGUAGE => data["hd_language_auto"] = json!(true),
            KEEP_LANGUAGE => (),
            language => data["hd_language"] = json!(language),
        }
        data
    }

    fn decode(data: &Value) -> Result<Self> {
        let fps = i32::try_from(data["fps"].as_i64().ok_or("Missing frame rate")?)?;
        let tier = i32::try_from(data["tier"].as_i64().ok_or("Missing texture tier")?)?;
        let text_layers = u32::try_from(data["text_layers"].as_u64().ok_or("Missing text layers")?)?;
        if !matches!(fps, -1 | 0 | 30 | 60 | 70 | 90 | 120) || !matches!(tier, 0 | 2 | 4 | 6) || text_layers > 7 {
            return Err("Invalid launcher preferences".into());
        }
        // Preserve older portable saves, but cap the next import at 4x.
        let tier = tier.min(4);
        let advanced_lighting = match data.get("advanced_lighting") {
            Some(value) => u32::from(value.as_bool().ok_or("Invalid advanced lighting preference")?),
            None => 1,
        };
        let hd_language = match (data.get("hd_language"), data.get("hd_language_auto")) {
            (Some(value), None) => value.as_u64().filter(|value| *value < 8)
                .ok_or("Invalid HD language preference")? as u32,
            (None, Some(Value::Bool(true))) => AUTO_LANGUAGE,
            (None, None) => KEEP_LANGUAGE,
            _ => return Err("Invalid HD language preference".into()),
        };
        let show_fps = match data.get("show_fps") {
            Some(value) => u32::from(value.as_bool().ok_or("Invalid FPS display preference")?),
            None => 0,
        };
        let read_display_preference = |name: &str, default, allowed: &[u32]| {
            match data.get(name) {
                Some(value) => value.as_u64().and_then(|value| u32::try_from(value).ok())
                    .filter(|value| allowed.contains(value))
                    .ok_or_else(|| format!("Invalid launcher preference {name}")),
                None => Ok(default),
            }
        };
        let resolution_mode = read_display_preference("resolution_mode", 0, &[0, 1, 2])?;
        let render_scale = read_display_preference("render_scale", 2, &[1, 2, 3, 4])?;
        let msaa_samples = read_display_preference("msaa_samples", 1, &[1, 2, 4, 8])?.min(4);
        let supersample = read_display_preference("supersample", 100, &[100, 125, 150, 175, 200])?;
        Ok(Self { fps, tier, text_layers, advanced_lighting, hd_language, show_fps,
            resolution_mode, render_scale, msaa_samples, supersample,
            anisotropy: read_display_preference("anisotropy", 1, &[1, 2, 4, 8, 16])? })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ActiveData {
    pub saves: PathBuf,
    pub assets: PathBuf,
    pub pending_preferences: Option<HostPreferences>,
}

fn stamp() -> Result<String> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos().to_string())
}

fn child(root: &Path, value: &Value) -> Result<PathBuf> {
    if value.is_null() {
        return Ok(root.to_owned());
    }
    let id = value.as_str().ok_or("Invalid data generation")?;
    if id.is_empty() || id.len() > 40 || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("Invalid data generation".into());
    }
    let generations = root.join(GENERATIONS);
    if !fs::symlink_metadata(&generations)?.is_dir() {
        return Err("Invalid data generations directory".into());
    }
    let path = generations.join(id);
    if !fs::symlink_metadata(&path)?.is_dir() {
        return Err("The selected data generation is missing".into());
    }
    Ok(path)
}

fn generation(root: &Path, path: &Path) -> Result<Value> {
    if path == root {
        Ok(Value::Null)
    } else {
        let component = path.strip_prefix(root.join(GENERATIONS))?;
        let id = component.to_str().ok_or("Invalid data generation path")?;
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("Invalid data generation path".into());
        }
        Ok(json!(id))
    }
}

fn read_json(path: &Path) -> Result<Value> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() > MAX_MANIFEST {
        return Err("Invalid portable data manifest".into());
    }
    let mut data = Vec::new();
    File::open(path)?.take(MAX_MANIFEST + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_MANIFEST {
        return Err("Portable data manifest is too large".into());
    }
    Ok(serde_json::from_slice(&data)?)
}

fn write_json(path: &Path, data: &Value) -> Result<()> {
    let mut file = OpenOptions::new().create_new(true).write(true).open(path)?;
    serde_json::to_writer_pretty(&mut file, data)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(())
}

fn publish(root: &Path, state: &ActiveData) -> Result<()> {
    let temporary = root.join(format!(".active-data-{}.tmp", stamp()?));
    let record = json!({
        "schema": 1,
        "saves": generation(root, &state.saves)?,
        "assets": generation(root, &state.assets)?,
        "preferences": state.pending_preferences.map(HostPreferences::encode),
    });
    write_json(&temporary, &record)?;
    if let Err(error) = fs::rename(&temporary, root.join(STATE)) {
        let _ = fs::remove_file(&temporary);
        return Err(error.into());
    }
    Ok(())
}

pub(crate) fn active(root: &Path) -> Result<ActiveData> {
    let data = match read_json(&root.join(STATE)) {
        Ok(data) => data,
        Err(error) if error.downcast_ref::<io::Error>().is_some_and(|e| e.kind() == io::ErrorKind::NotFound) => {
            return Ok(ActiveData { saves: root.to_owned(), assets: root.to_owned(), pending_preferences: None });
        }
        Err(error) => return Err(error),
    };
    if data["schema"].as_u64() != Some(1) {
        return Err("Unsupported data generation record".into());
    }
    let pending_preferences = (!data["preferences"].is_null())
        .then(|| HostPreferences::decode(&data["preferences"])).transpose()?;
    Ok(ActiveData {
        saves: child(root, &data["saves"])?,
        assets: child(root, &data["assets"])?,
        pending_preferences,
    })
}

pub(crate) fn acknowledge_preferences(root: &Path, state: &mut ActiveData) -> Result<()> {
    if state.pending_preferences.is_some() {
        let mut updated = state.clone();
        updated.pending_preferences = None;
        publish(root, &updated)?;
        *state = updated;
    }
    Ok(())
}

fn safe_component(value: &str) -> bool {
    !matches!(value, "" | "." | "..")
        && !value.contains(['\\', ':'])
        && !value.chars().any(char::is_control)
}

fn safe_member(name: &str) -> Result<()> {
    if !name.split('/').all(safe_component)
        || !(name == HOST_SETTINGS || name == "Game/DeadSpace.ipa"
            || name.starts_with("Textures/")
            || name.starts_with("Progress/Documents/")
            || name.starts_with("Progress/Library/"))
    {
        return Err(format!("Unsupported portable data member: {name}").into());
    }
    Ok(())
}

fn plain_file(root: &Path, name: &str) -> Result<PathBuf> {
    let mut path = root.to_owned();
    let mut components = name.split('/').peekable();
    while let Some(part) = components.next() {
        path.push(part);
        let metadata = fs::symlink_metadata(&path)?;
        let expected_type = if components.peek().is_some() {
            metadata.is_dir()
        } else {
            metadata.is_file()
        };
        if !expected_type {
            return Err(format!("Linked or invalid portable data member: {name}").into());
        }
    }
    Ok(path)
}

fn copy_checked(source: &Path, destination: &Path, expected_size: Option<u64>) -> Result<(u64, String)> {
    let mut input = File::open(source)?;
    let size = input.metadata()?.len();
    if expected_size.is_some_and(|actual| actual != size) {
        return Err("Portable data member size mismatch".into());
    }
    fs::create_dir_all(destination.parent().ok_or("Invalid data path")?)?;
    let mut output = OpenOptions::new().create_new(true).write(true).open(destination)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0_u8; 128 * 1024];
    let mut copied = 0_u64;
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        copied = copied.checked_add(count as u64).ok_or("Portable data size overflow")?;
        if copied > size {
            return Err("A source file changed while copying it".into());
        }
        hash.update(&buffer[..count]);
        output.write_all(&buffer[..count])?;
    }
    if copied != size {
        return Err("A source file changed while copying it".into());
    }
    output.sync_all()?;
    Ok((copied, format!("{:x}", hash.finalize())))
}

fn record_file(source: &Path, out: &Path, name: &str, entries: &mut Vec<Value>) -> Result<()> {
    safe_member(name)?;
    if !fs::symlink_metadata(source)?.is_file() {
        return Err("Portable data must contain regular files".into());
    }
    let (size, hash) = copy_checked(source, &out.join(name), None)?;
    entries.push(json!({"path": name, "size": size, "sha256": hash}));
    Ok(())
}

fn record_tree(source: &Path, out: &Path, prefix: &str, entries: &mut Vec<Value>) -> Result<()> {
    match fs::symlink_metadata(source) {
        Ok(metadata) if metadata.is_dir() => (),
        Ok(_) => return Err("Linked portable source directory".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().ok_or("Invalid portable file name")?;
        if !safe_component(name) {
            return Err("Invalid portable file name".into());
        }
        if matches!((prefix, name), ("Progress/Library", "Caches") | ("Progress/Documents", ".AudioCache")) {
            continue;
        }
        let path = format!("{prefix}/{name}");
        if entry.file_type()?.is_dir() {
            record_tree(&entry.path(), out, &path, entries)?;
        } else {
            record_file(&entry.path(), out, &path, entries)?;
        }
    }
    Ok(())
}

pub(crate) fn export(
    state: &ActiveData,
    destination: &Path,
    preferences: HostPreferences,
    resource: Option<&LaunchResource>,
    include_textures: bool,
) -> Result<PathBuf> {
    export_snapshot(state, destination, preferences, resource, include_textures, false)?
        .ok_or_else(|| "No saved progress was found to rescue".into())
}

fn export_snapshot(
    state: &ActiveData,
    destination: &Path,
    preferences: HostPreferences,
    resource: Option<&LaunchResource>,
    include_textures: bool,
    allow_empty: bool,
) -> Result<Option<PathBuf>> {
    let id = stamp()?;
    let output = destination.join(format!("Dead Space Mobile Data-{id}"));
    let temporary = destination.join(format!(".deadspace-data-{id}.partial"));
    fs::create_dir(&temporary)?;
    let result = (|| {
        let mut entries = Vec::new();
        let settings = temporary.join(".settings");
        write_json(&settings, &preferences.encode())?;
        record_file(&settings, &temporary, HOST_SETTINGS, &mut entries)?;
        fs::remove_file(settings)?;
        let guest = state.saves.join(SANDBOX);
        record_tree(&guest.join("Documents"), &temporary, "Progress/Documents", &mut entries)?;
        record_tree(&guest.join("Library"), &temporary, "Progress/Library", &mut entries)?;
        if resource.is_none() && entries.len() == 1 {
            return if allow_empty {
                Ok(None)
            } else {
                Err("No saved progress was found to rescue".into())
            };
        }
        let mut texture_tier = None;
        if let Some(source) = resource {
            resources::inspect_ipa(&source.ipa)?;
            record_file(&source.ipa, &temporary, "Game/DeadSpace.ipa", &mut entries)?;
            if let Some(textures) = source.textures.as_ref().filter(|_| include_textures) {
                record_tree(&textures.path, &temporary, "Textures", &mut entries)?;
                texture_tier = Some(textures.tier);
            }
        }
        entries.sort_by(|left, right| left["path"].as_str().cmp(&right["path"].as_str()));
        let manifest = temporary.join(MANIFEST);
        write_json(&manifest, &json!({
            "kind": SIGNATURE, "schema": 1, "entries": entries, "texture_tier": texture_tier,
        }))?;
        if fs::metadata(&manifest)?.len() > MAX_MANIFEST {
            return Err("The portable data inventory is too large".into());
        }
        fs::rename(&temporary, &output)?;
        Ok(Some(output))
    })();
    if !matches!(&result, Ok(Some(_))) {
        let _ = fs::remove_dir_all(temporary);
    }
    result
}

/// Import a separate QA generation. The currently selected generation remains
/// on disk and is also exported in the standard Files restore format.
pub(crate) fn import_test_saves(
    root: &Path,
    previous: &ActiveData,
    preferences: HostPreferences,
) -> Result<(ActiveData, Option<PathBuf>)> {
    let current = active(root)?;
    if current.saves != previous.saves || current.assets != previous.assets
        || current.pending_preferences != previous.pending_preferences
    {
        return Err("Active saved data changed; reopen the launcher and retry".into());
    }
    let backups = root.join("Test Save Backups");
    fs::create_dir_all(&backups)?;
    if !fs::symlink_metadata(&backups)?.is_dir() {
        return Err("Invalid test save backup folder".into());
    }
    let backup = export_snapshot(previous, &backups, preferences, None, false, true)?;
    let generations = root.join(GENERATIONS);
    fs::create_dir_all(&generations)?;
    if !fs::symlink_metadata(&generations)?.is_dir() {
        return Err("Invalid data generations directory".into());
    }
    let id = stamp()?;
    let stage = generations.join(format!(".{id}.pending"));
    let imported = generations.join(id);
    fs::create_dir(&stage)?;
    let result = (|| {
        let var = stage.join(SANDBOX).join("Documents/var");
        fs::create_dir_all(&var)?;
        let story: [(&str, &[u8]); 3] = [
            ("CheckpointSave", include_bytes!("ios_test_saves/00_CheckpointSave.sb")),
            ("LevelSave", include_bytes!("ios_test_saves/00_LevelSave.sb")),
            ("SurvivalSave", include_bytes!("ios_test_saves/00_SurvivalSave.sb")),
        ];
        for slot in 0..3 {
            for (name, contents) in story {
                write_test_save(&var.join(format!("{slot:02}_{name}.sb")), contents)?;
            }
        }
        let shared: [(&str, &[u8]); 3] = [
            ("AchievementsSave.sb", include_bytes!("ios_test_saves/AchievementsSave.sb")),
            ("Core.sb", include_bytes!("ios_test_saves/Core.sb")),
            ("settings.sb", include_bytes!("ios_test_saves/settings.sb")),
        ];
        for (name, contents) in shared {
            write_test_save(&var.join(name), contents)?;
        }
        fs::rename(&stage, &imported)?;
        let next = ActiveData { saves: imported.clone(), ..previous.clone() };
        if let Err(error) = publish(root, &next) {
            let _ = fs::remove_dir_all(&imported);
            return Err(error);
        }
        Ok((next, backup))
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(stage);
    }
    result
}

fn write_test_save(path: &Path, contents: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new().create_new(true).write(true).open(path)?;
    file.write_all(contents)?;
    file.sync_all()?;
    Ok(())
}

pub(crate) fn restore(root: &Path, backup: &Path, previous: &ActiveData) -> Result<ActiveData> {
    if !fs::symlink_metadata(backup)?.is_dir() {
        return Err("Select a regular Dead Space Mobile Data folder".into());
    }
    let manifest = read_json(&backup.join(MANIFEST))?;
    if manifest["kind"] != SIGNATURE || manifest["schema"].as_u64() != Some(1) {
        return Err("Select a Dead Space Mobile Data folder".into());
    }
    let entries = manifest["entries"].as_array().ok_or("Missing portable data inventory")?;
    let settings = plain_file(backup, HOST_SETTINGS)?;
    let preferences = HostPreferences::decode(&read_json(&settings)?)?;
    let id = stamp()?;
    let generations = root.join(GENERATIONS);
    fs::create_dir_all(&generations)?;
    if !fs::symlink_metadata(&generations)?.is_dir() {
        return Err("Invalid data generations directory".into());
    }
    let stage = generations.join(format!(".{id}.pending"));
    let restored = generations.join(id);
    fs::create_dir(&stage)?;
    let result = (|| {
        let mut seen = HashSet::new();
        let mut ipa_id = None;
        let mut has_textures = false;
        let mut progress = 0_usize;
        for entry in entries {
            let name = entry["path"].as_str().ok_or("Missing portable data path")?;
            safe_member(name)?;
            if !seen.insert(name.to_lowercase()) {
                return Err(format!("Duplicate portable data member: {name}").into());
            }
            let size = entry["size"].as_u64().ok_or("Missing portable data size")?;
            let source = plain_file(backup, name)?;
            let target = if let Some(guest) = name.strip_prefix("Progress/") {
                progress += 1;
                stage.join(SANDBOX).join(guest)
            } else {
                has_textures |= name.starts_with("Textures/");
                stage.join(name)
            };
            let (_, actual) = copy_checked(&source, &target, Some(size))?;
            if entry["sha256"].as_str() != Some(actual.as_str()) {
                return Err(format!("Portable data checksum mismatch: {name}").into());
            }
            if name == "Game/DeadSpace.ipa" {
                resources::inspect_ipa(&target)?;
                ipa_id = Some(actual);
            }
        }
        if !seen.contains(&HOST_SETTINGS.to_lowercase()) || (ipa_id.is_none() && progress == 0) {
            return Err("No game or saved progress in the selected folder".into());
        }
        let tier = manifest["texture_tier"].as_str().filter(|tier| matches!(*tier, "2" | "4" | "6"));
        if has_textures != tier.is_some()
            || (has_textures && (ipa_id.is_none() || !resources::has_textures(&stage.join("Textures"))))
        {
            return Err("Portable textures require the original IPA and a valid texture tier".into());
        }
        let checked_preferences = HostPreferences::decode(&read_json(&stage.join(HOST_SETTINGS))?)?;
        if checked_preferences != preferences {
            return Err("The portable settings changed during import".into());
        }
        let includes_game = ipa_id.is_some();
        if let Some(hash) = ipa_id {
            let key = match tier {
                Some(tier) => format!("{hash}-{tier}"),
                None => hash,
            };
            let content = stage.join("launcher-content").join(&key);
            fs::create_dir_all(&content)?;
            fs::rename(stage.join("Game/DeadSpace.ipa"), content.join("DeadSpace.ipa"))?;
            if has_textures {
                fs::rename(stage.join("Textures"), content.join("textures"))?;
            }
            resources::write_settings(&stage, &json!({"resource": key, "resource_mode": "local"}))?;
        }
        fs::rename(&stage, &restored)?;
        let next = ActiveData {
            saves: restored.clone(),
            assets: if includes_game { restored.clone() } else { previous.assets.clone() },
            pending_preferences: Some(preferences),
        };
        if let Err(error) = publish(root, &next) {
            let _ = fs::remove_dir_all(&restored);
            return Err(error);
        }
        Ok(next)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(stage);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texture_import_preferences_cap_only_the_legacy_six() {
        for (tier, expected) in [(0, 0), (2, 2), (4, 4), (6, 4)] {
            let original = HostPreferences { tier, ..HostPreferences::default() };
            assert_eq!(HostPreferences::decode(&original.encode()).unwrap().tier, expected);
        }
        for tier in [-1, 1, 3, 5, 8] {
            let original = HostPreferences { tier, ..HostPreferences::default() };
            assert!(HostPreferences::decode(&original.encode()).is_err());
        }
    }

    #[test]
    fn frame_rate_backup_preserves_new_and_legacy_limits() {
        assert_eq!(HostPreferences::default().fps, 60);
        for fps in [-1, 0, 30, 60, 70, 90, 120] {
            let original = HostPreferences { fps, ..HostPreferences::default() };
            assert_eq!(HostPreferences::decode(&original.encode()).unwrap(), original);
        }
        for fps in [-2, 1, 59, 71, 121, i32::MAX] {
            let mut data = HostPreferences::default().encode();
            data["fps"] = json!(fps);
            assert!(HostPreferences::decode(&data).is_err());
        }
    }

    #[test]
    fn language_backup_preserves_automatic_explicit_and_legacy_choices() {
        for hd_language in [AUTO_LANGUAGE, KEEP_LANGUAGE, 0, 1, 2, 3, 4, 5, 6, 7] {
            let original = HostPreferences { hd_language, ..HostPreferences::default() };
            assert_eq!(HostPreferences::decode(&original.encode()).unwrap(), original);
        }
        let mut data = HostPreferences::default().encode();
        assert!(data.get("hd_language").is_none());
        assert_eq!(data["hd_language_auto"], true);
        data["hd_language"] = json!(0);
        assert!(HostPreferences::decode(&data).is_err());
        let mut legacy = HostPreferences { hd_language: KEEP_LANGUAGE, ..HostPreferences::default() }.encode();
        assert!(legacy.get("hd_language_auto").is_none());
        legacy["hd_language"] = json!(8);
        assert!(HostPreferences::decode(&legacy).is_err());
    }

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("dead-space-test-saves-{}", stamp().unwrap()));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn completed_test_slots_switch_together_and_keep_a_restorable_backup() {
        let root = TestRoot::new();
        let guest = root.0.join(SANDBOX).join("Documents/var");
        fs::create_dir_all(&guest).unwrap();
        let original = guest.join("00_CheckpointSave.sb");
        fs::write(&original, b"original progress").unwrap();
        let previous = active(&root.0).unwrap();
        let prefs = HostPreferences::default();
        let (next, backup) = import_test_saves(&root.0, &previous, prefs).unwrap();
        let backup = backup.unwrap();
        assert_eq!(fs::read(backup.join("Progress/Documents/var/00_CheckpointSave.sb")).unwrap(),
            b"original progress");
        assert_eq!(fs::read(&original).unwrap(), b"original progress");
        assert_eq!(next.assets, previous.assets);
        assert_eq!(active(&root.0).unwrap().saves, next.saves);
        let new_var = next.saves.join(SANDBOX).join("Documents/var");
        for slot in 0..3 {
            assert_eq!(fs::read(new_var.join(format!("{slot:02}_CheckpointSave.sb"))).unwrap(),
                include_bytes!("ios_test_saves/00_CheckpointSave.sb"));
            assert_eq!(fs::read(new_var.join(format!("{slot:02}_LevelSave.sb"))).unwrap(),
                include_bytes!("ios_test_saves/00_LevelSave.sb"));
        }
        let restored = restore(&root.0, &backup, &next).unwrap();
        assert_eq!(fs::read(restored.saves.join(SANDBOX).join("Documents/var/00_CheckpointSave.sb")).unwrap(),
            b"original progress");
    }

    #[test]
    fn unavailable_backup_preserves_the_active_save_root() {
        let root = TestRoot::new();
        let guest = root.0.join(SANDBOX).join("Documents/var");
        fs::create_dir_all(&guest).unwrap();
        fs::write(guest.join("00_CheckpointSave.sb"), b"preserve me").unwrap();
        fs::write(root.0.join("Test Save Backups"), b"directory is unavailable").unwrap();
        let previous = active(&root.0).unwrap();
        assert!(import_test_saves(&root.0, &previous, HostPreferences::default()).is_err());
        assert_eq!(active(&root.0).unwrap().saves, previous.saves);
        assert_eq!(fs::read(guest.join("00_CheckpointSave.sb")).unwrap(), b"preserve me");
    }
}
