/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
//! Edit existing story scalars and the shared settings of an iOS Dead Space save.
//! Layout, scalar ranges and FNV-1 checksum follow the Android SaveScalarEditor.
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{self, Read},
    ops::Range,
    path::{Path, PathBuf},
};

type Result<T> = io::Result<T>;

#[path = "ios_save_editor_dlc.rs"]
mod dlc;

const FILE_LIMIT: u64 = 16 * 1024 * 1024;
pub(crate) type Edits = BTreeMap<String, String>;
const MAX_FIELDS: usize = 512;
const QUICK_FIELDS: [(&str, u32); 6] = [
    ("player/inventory/credits", 9_999_999),
    ("player/inventory/nodes", 99_999),
    ("player/upgrade_level_rig", 4),
    ("player/weapons/burst_rifle/available", 1),
    ("player/weapons/burst_rifle/clip", 999),
    ("player/weapons/burst_rifle/altmode", 1),
];

#[derive(Clone, Copy)]
enum Scalar {
    Integer(u32),
    Toggle,
    Float(f32),
}

fn schema(path: &str, kind: u16, shared: bool) -> Option<Scalar> {
    if dlc::is_module(path) {
        return (shared && kind == 9).then_some(Scalar::Toggle);
    }
    let quick = QUICK_FIELDS.iter().find(|(key, _)| *key == path);
    let setting = matches!(
        path,
        "auto_reload"
            | "subtitles_enabled"
            | "tutorials_enabled"
            | "y_flipped"
            | "sfx_volume"
            | "music_volume"
            | "brightness"
            | "sensitivity"
    );
    let story = matches!(
        path,
        "player/hp"
            | "player/upgrade_level_health"
            | "player/upgrade_level_o2"
            | "player/telekinesis_available"
            | "player/plasmasaw_available"
            | "misc/gameCompleted"
            | "misc/plus"
            | "plus_unlocked"
    ) || (path.starts_with("player/weapons/")
        && (path.ends_with("/clip") || path.ends_with("/available") || path.ends_with("/altmode")))
        || ((path.starts_with("levelCompletes/") || path.starts_with("achievementCompletes/"))
            && path.ends_with("/complete"));
    if !(setting || !shared && (story || quick.is_some())) {
        return None;
    }
    match kind {
        5 | 6 => Some(Scalar::Integer(
            quick.map_or(1_000_000_000, |(_, limit)| *limit),
        )),
        9 => Some(Scalar::Toggle),
        10 if quick.is_none() => Some(Scalar::Float(
            if matches!(path, "sfx_volume" | "music_volume" | "brightness") {
                1.0
            } else {
                1_000_000.0
            },
        )),
        _ => None,
    }
}

fn bad(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn u32_at(data: &[u8], at: usize) -> Result<u32> {
    let bytes = data
        .get(at..)
        .and_then(|tail| tail.first_chunk::<4>())
        .ok_or_else(|| bad("Truncated save number"))?;
    Ok(u32::from_le_bytes(*bytes))
}

pub(crate) fn checksum(data: &[u8]) -> u32 {
    data.iter().fold(0x811c9dc5, |hash: u32, byte| {
        hash.wrapping_mul(0x01000193) ^ u32::from(*byte)
    })
}

struct Save<'a> {
    raw: &'a [u8],
    data: Range<usize>,
    strings: Range<usize>,
    objects: Vec<u32>,
    boundaries: Vec<usize>,
    names: Vec<&'a str>,
}

impl<'a> Save<'a> {
    fn parse(raw: &'a [u8]) -> Result<Self> {
        if !raw.starts_with(b"SBIN\x02\x00\x00\x00") || raw.len() as u64 > FILE_LIMIT {
            return Err(bad("Expected SBIN v2"));
        }
        let mut sections = HashMap::new();
        let mut at = 8;
        while at < raw.len() {
            let header = raw
                .get(at..at + 12)
                .ok_or_else(|| bad("Truncated SBIN section"))?;
            let tag: [u8; 4] = header[..4].try_into().unwrap();
            let start = at + 12;
            let size = u32_at(header, 4)? as usize;
            let end = start
                .checked_add(size)
                .ok_or_else(|| bad("Section size overflow"))?;
            let section = raw
                .get(start..end)
                .ok_or_else(|| bad("Section outside save"))?;
            if checksum(section) != u32_at(header, 8)? || sections.insert(tag, start..end).is_some()
            {
                return Err(bad("Invalid SBIN checksum or duplicate section"));
            }
            at = (end + 3) & !3;
            if at > raw.len() {
                return Err(bad("Truncated SBIN padding"));
            }
        }
        let data = sections
            .remove(b"DATA")
            .ok_or_else(|| bad("Missing DATA section"))?;
        let table = raw
            .get(
                sections
                    .remove(b"OHDR")
                    .ok_or_else(|| bad("Missing OHDR section"))?,
            )
            .unwrap();
        let string_range = sections.remove(b"STRS").ok_or_else(|| bad("Missing STRS section"))?;
        let strings = &raw[string_range.clone()];
        if table.is_empty() || table.len() % 4 != 0 || table.len() / 4 > 65535 || data.len() < 4 {
            return Err(bad("Invalid save object table"));
        }
        let objects: Vec<_> = table
            .chunks_exact(4)
            .map(|chunk| u32::from_le_bytes(chunk.try_into().unwrap()))
            .collect();
        let mut boundaries = vec![data.len()];
        for &object in &objects {
            let offset = (object >> 3) as usize;
            if !matches!(object & 7, 1 | 2) || offset > data.len() - 4 {
                return Err(bad("Invalid save object offset"));
            }
            boundaries.push(offset);
        }
        if objects[0] & 7 != 1 {
            return Err(bad("Invalid save root"));
        }
        boundaries.sort_unstable();
        boundaries.dedup();

        let count = u32_at(strings, 0)? as usize;
        if count > 65535 {
            return Err(bad("Invalid save string count"));
        }
        let mut names = Vec::with_capacity(count);
        at = 4;
        for _ in 0..count {
            let size = u32_at(strings, at)? as usize;
            at += 4;
            let end = at
                .checked_add(size)
                .ok_or_else(|| bad("String size overflow"))?;
            let text = strings
                .get(at..end)
                .ok_or_else(|| bad("Truncated save string"))?;
            names.push(std::str::from_utf8(text).map_err(|_| bad("Invalid save UTF-8"))?);
            at = end;
        }
        if at != strings.len() {
            return Err(bad("Extra bytes in save string table"));
        }
        Ok(Self {
            raw,
            data,
            strings: string_range,
            objects,
            boundaries,
            names,
        })
    }

    fn fields(&self, index: usize) -> Result<Vec<(&'a str, u16, usize)>> {
        let object = self
            .objects
            .get(index)
            .ok_or_else(|| bad("Missing save object"))?;
        if object & 7 != 1 {
            return Err(bad("Invalid referenced save object"));
        }
        let data = &self.raw[self.data.clone()];
        let start = (object >> 3) as usize;
        let header = u32_at(data, start)?;
        let size = (header >> 16) as usize;
        let end = start + size;
        let next = self.boundaries.partition_point(|&offset| offset <= start);
        if size < 4 || self.boundaries.get(next).is_none_or(|&limit| end > limit) {
            return Err(bad("Overlapping save object"));
        }
        let count = (header & 0xffff) as usize;
        let mut cursor = start + 4;
        let mut seen = HashSet::new();
        let mut fields = Vec::with_capacity(count);
        for _ in 0..count {
            if cursor + 8 > end {
                return Err(bad("Truncated save field"));
            }
            let number = u16::from_le_bytes(data[cursor..cursor + 2].try_into().unwrap());
            let kind = u16::from_le_bytes(data[cursor + 2..cursor + 4].try_into().unwrap());
            let field_name = number
                .checked_sub(1)
                .and_then(|value| self.names.get(value as usize))
                .ok_or_else(|| bad("Missing field name"))?;
            if !seen.insert(field_name) {
                return Err(bad("Duplicate field name"));
            }
            let relative = u32_at(data, cursor + 4)? as usize;
            let offset = start
                .checked_add(relative)
                .ok_or_else(|| bad("Field offset overflow"))?;
            let width = match kind {
                5 | 6 | 10 | 15 => 4,
                9 | 13 => 2,
                _ => return Err(bad("Unsupported save field layout")),
            };
            let stored_width = if kind == 9 { 1 } else { width };
            if offset < cursor + 8 || offset > cursor + 10 || offset + stored_width > end {
                return Err(bad("Field outside save object"));
            }
            fields.push((*field_name, kind, self.data.start + offset));
            cursor = offset + width;
        }
        Ok(fields)
    }

    fn scalar(&self, key: &str) -> Result<Option<(u16, usize)>> {
        let mut object = 0;
        let mut parts = key.split('/').peekable();
        let mut visited = HashSet::new();
        while let Some(part) = parts.next() {
            if !visited.insert(object) {
                return Err(bad("Cyclic save object"));
            }
            let Some((_, kind, offset)) = self
                .fields(object)?
                .into_iter()
                .find(|(name, _, _)| *name == part)
            else {
                return Ok(None);
            };
            if parts.peek().is_none() {
                return Ok(Some((kind, offset)));
            }
            if kind != 15 {
                return Err(bad("Invalid save reference"));
            }
            object = u32_at(self.raw, offset)? as usize;
        }
        Ok(None)
    }

    fn editable_values(&self, shared: bool) -> Result<Edits> {
        let mut values = Edits::new();
        self.collect(0, "", &mut HashSet::new(), shared, &mut values)?;
        if shared {
            self.read_modules(&mut values)?;
        }
        Ok(values)
    }

    fn collect(
        &self,
        object: usize,
        prefix: &str,
        visited: &mut HashSet<usize>,
        shared: bool,
        values: &mut Edits,
    ) -> Result<()> {
        if visited.len() >= 16 || !visited.insert(object) {
            return Err(bad("Invalid save graph"));
        }
        for (name, kind, offset) in self.fields(object)? {
            if name.contains('/') {
                continue;
            }
            let path = format!("{prefix}{name}");
            if kind == 15 {
                // The Android editor leaves pool-backed arrays and objects
                // unrelated to its editable schema intact.
                let relevant = matches!(
                    path.as_str(),
                    "player" | "misc" | "dlc_modules" | "levelCompletes" | "achievementCompletes"
                ) || path.starts_with("player/")
                    || path.starts_with("dlc_modules/")
                    || path.starts_with("levelCompletes/")
                    || path.starts_with("achievementCompletes/");
                if relevant {
                    let reference = u32_at(self.raw, offset)? as usize;
                    let index = self
                        .objects
                        .get(reference)
                        .ok_or_else(|| bad("Missing save reference"))?;
                    if index & 7 == 1 && !visited.contains(&reference) {
                        self.collect(reference, &format!("{path}/"), visited, shared, values)?;
                    }
                }
            } else if schema(&path, kind, shared).is_some() {
                if values.len() >= MAX_FIELDS {
                    return Err(bad("Too many editable save fields"));
                }
                values.insert(path, self.value(kind, offset)?);
            }
        }
        visited.remove(&object);
        Ok(())
    }

    fn value(&self, kind: u16, offset: usize) -> Result<String> {
        Ok(match kind {
            9 => self.raw[offset].to_string(),
            10 => f32::from_bits(u32_at(self.raw, offset)?).to_string(),
            _ => u32_at(self.raw, offset)?.to_string(),
        })
    }

    fn apply(&self, edits: &Edits, shared: bool) -> Result<(Vec<u8>, HashSet<String>)> {
        if shared && edits.keys().any(|path| dlc::is_module(path)) {
            if let Some(expanded) = self.expand_modules(edits)? {
                // Resolve offsets afresh after inserting the missing objects.
                return Save::parse(&expanded)?.apply_scalars(edits, true);
            }
        }
        self.apply_scalars(edits, shared)
    }

    fn apply_scalars(&self, edits: &Edits, shared: bool) -> Result<(Vec<u8>, HashSet<String>)> {
        let mut content = self.raw.to_vec();
        let mut applied = Vec::new();
        for (path, value) in edits {
            let Some((kind, offset)) = self.scalar(path)? else {
                continue;
            };
            let field =
                schema(path, kind, shared).ok_or_else(|| bad("Unsupported editable save field"))?;
            let raw = match field {
                Scalar::Toggle => value
                    .parse::<u32>()
                    .ok()
                    .filter(|value| *value <= 1)
                    .ok_or_else(|| bad("Expected a switch value of 0 or 1"))?,
                Scalar::Integer(maximum) => value
                    .parse::<u32>()
                    .ok()
                    .filter(|value| *value <= maximum)
                    .ok_or_else(|| bad("Integer exceeds the supported range"))?,
                Scalar::Float(maximum) => value
                    .parse::<f32>()
                    .ok()
                    .filter(|value| (0.0..=maximum).contains(value))
                    .ok_or_else(|| bad("Number exceeds the supported range"))?
                    .to_bits(),
            };
            let bytes = raw.to_le_bytes();
            let width = if kind == 9 { 1 } else { bytes.len() };
            let range = offset..offset + width;
            content[range.clone()].copy_from_slice(&bytes[..width]);
            applied.push((path, kind, range, bytes));
        }
        let digest = checksum(&content[self.data.clone()]);
        content[self.data.start - 4..self.data.start].copy_from_slice(&digest.to_le_bytes());
        let verified = Save::parse(&content)?;
        let mut verified_paths = HashSet::new();
        for (path, kind, range, bytes) in applied {
            if verified.scalar(path)? != Some((kind, range.start))
                || verified.raw[range.clone()] != bytes[..range.len()]
            {
                return Err(bad("Edited save field could not be verified"));
            }
            verified_paths.insert(path.clone());
        }
        Ok((content, verified_paths))
    }
}

// The native game consults settings.sb before the device language. Present a
// private, validated view of its string field without writing to the save.
// Only the root language field may reference this one-based STRS entry.
fn localized_settings(raw: &[u8], bank: &str) -> Result<Option<Vec<u8>>> {
    const BANKS: [&str; 7] = ["CHS_CN", "ENG_US", "FRE_FR", "GER_DE", "ITA_IT", "KOR_KR", "SPA_ES"];
    if !BANKS.contains(&bank) {
        return Err(bad("Unsupported target language"));
    }
    let save = Save::parse(raw)?;
    let Some((13, field)) = save.scalar("language")? else {
        return Err(bad("Missing language string"));
    };
    let index_at = |offset: usize| u16::from_le_bytes([raw[offset], raw[offset + 1]]);
    let reference = index_at(field);
    let index = reference.checked_sub(1).ok_or_else(|| bad("Null language"))? as usize;
    let old = *save.names.get(index).ok_or_else(|| bad("Invalid language reference"))?;
    if old == bank {
        return Ok(None);
    }
    if !BANKS.contains(&old) && old != "JPN_JP" {
        return Err(bad("Unknown saved language"));
    }
    for object in 0..save.objects.len() {
        for (name, kind, offset) in save.fields(object)? {
            if name == old || (kind == 13 && offset != field && index_at(offset) == reference) {
                return Err(bad("Shared language reference"));
            }
        }
    }
    // All recognized codes are six bytes. Keep every offset and the file length.
    let position = save.strings.start + 8
        + save.names[..index].iter().map(|s| s.len() + 4).sum::<usize>();
    let mut view = raw.to_vec();
    view[position..position + old.len()].copy_from_slice(bank.as_bytes());
    let hash = checksum(&view[save.strings.clone()]);
    view[save.strings.start - 4..save.strings.start].copy_from_slice(&hash.to_le_bytes());
    Ok(Some(view))
}

#[cfg(target_os = "ios")]
pub(crate) fn language_view(file: &File, bank: &str) -> Result<Option<Vec<u8>>> {
    use std::os::unix::fs::FileExt;
    let len = file.metadata()?.len();
    if len > FILE_LIMIT {
        return Err(bad("Settings exceed the size limit"));
    }
    let mut raw = vec![0; len as usize];
    // Leave the descriptor at byte zero on every fallback.
    file.read_exact_at(&mut raw, 0)?;
    localized_settings(&raw, bank)
}

fn load(path: &Path) -> Result<Vec<u8>> {
    let input = File::open(path)?;
    let mut bytes = Vec::new();
    input.take(FILE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err(bad("Save exceeds the size limit"));
    }
    Ok(bytes)
}

fn files(root: &Path, slot: u8) -> Result<Vec<PathBuf>> {
    if slot == 3 {
        let name = PathBuf::from("settings.sb");
        return match fs::symlink_metadata(root.join(&name)) {
            Ok(metadata) if metadata.is_file() => Ok(vec![name]),
            Ok(_) => Err(bad("Shared settings must be a regular file")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error),
        };
    }
    if slot > 2 {
        return Err(bad("Invalid story slot"));
    }
    let mut names = Vec::new();
    for suffix in ["CheckpointSave", "LevelSave"] {
        let name = PathBuf::from(format!("{slot:02}_{suffix}.sb"));
        match fs::symlink_metadata(root.join(&name)) {
            Ok(metadata) if metadata.is_file() => names.push(name),
            Ok(_) => return Err(bad("Story save must be a regular file")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    Ok(names)
}

pub(crate) fn read(root: &Path, slot: u8) -> Result<Edits> {
    let mut values = Edits::new();
    for name in files(root, slot)? {
        let raw = load(&root.join(name))?;
        for (key, value) in Save::parse(&raw)?.editable_values(slot == 3)? {
            values.entry(key).or_insert(value);
        }
    }
    Ok(values)
}

fn copy_tree(source: &Path, target: &Path) -> Result<()> {
    for item in fs::read_dir(source)? {
        let item = item?;
        let contents = item.file_type()?;
        let destination = target.join(item.file_name());
        if contents.is_file() {
            fs::copy(item.path(), &destination)?;
            // On Windows FlushFileBuffers requires a writable handle.
            #[cfg(windows)]
            File::options().write(true).open(destination)?.sync_all()?;
            #[cfg(not(windows))]
            File::open(destination)?.sync_all()?;
        } else if contents.is_dir() {
            fs::create_dir(&destination)?;
            copy_tree(&item.path(), &destination)?;
        } else {
            return Err(bad("Unexpected linked file in save directory"));
        }
    }
    Ok(())
}

#[cfg(target_os = "ios")]
fn swap(left: &Path, right: &Path) -> Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let left = CString::new(left.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let right = CString::new(right.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // A single APFS operation leaves either the original or the fully checked
    // edit in the guest directory. The other directory remains recoverable.
    if unsafe { libc::renamex_np(left.as_ptr(), right.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "ios")]
pub(crate) fn edit(root: &Path, backup_root: &Path, slot: u8, changes: &Edits) -> Result<()> {
    edit_with_swap(root, backup_root, slot, changes, swap)
}

#[cfg(any(target_os = "ios", test))]
fn edit_with_swap(
    root: &Path,
    backup_root: &Path,
    slot: u8,
    changes: &Edits,
    swap: impl FnOnce(&Path, &Path) -> Result<()>,
) -> Result<()> {
    use std::{
        io::Write,
        time::{SystemTime, UNIX_EPOCH},
    };
    if changes.is_empty() {
        return Ok(());
    }
    if changes.len() > MAX_FIELDS {
        return Err(bad("Too many edited fields"));
    }
    let paths = files(root, slot)?;
    if paths.is_empty() {
        return Err(bad("This save does not exist"));
    }
    if !fs::symlink_metadata(root)?.is_dir() {
        return Err(bad("Invalid guest save directory"));
    }
    fs::create_dir_all(backup_root)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let backup = backup_root.join(format!("slot-{}-{stamp}", slot + 1));
    let stage = backup_root.join(format!(".pending-slot-{}-{stamp}", slot + 1));
    fs::create_dir(&stage)?;
    let result = (|| {
        copy_tree(root, &stage)?;
        let mut written = HashSet::new();
        for path in paths {
            let target = stage.join(path);
            let before = load(&target)?;
            let (after, applied) = Save::parse(&before)?.apply(changes, slot == 3)?;
            if applied.is_empty() {
                continue;
            }
            let mut file = File::create(target)?;
            file.write_all(&after)?;
            file.sync_all()?;
            written.extend(applied);
        }
        if written.len() != changes.len() {
            return Err(bad("A selected field is missing in this save"));
        }
        swap(root, &stage)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&stage);
    } else if let Err(error) = fs::rename(&stage, &backup) {
        eprintln!(
            "[IOSHost] original saves retained at {}: {error}",
            stage.display()
        );
    }
    result
}

#[cfg(test)]
mod language_tests {
    use super::*;

    const SETTINGS: &[u8] = include_bytes!("ios_test_saves/settings.sb");

    #[test]
    fn settings_view_changes_only_the_language_and_strs_checksum() {
        let original = Save::parse(SETTINGS).unwrap();
        let scalar_settings = original.editable_values(true).unwrap();
        assert!(localized_settings(SETTINGS, "CHS_CN").unwrap().is_none());
        for bank in ["ENG_US", "FRE_FR", "GER_DE", "ITA_IT", "KOR_KR", "SPA_ES"] {
            let bytes = localized_settings(SETTINGS, bank).unwrap().unwrap();
            assert_eq!(bytes.len(), SETTINGS.len());
            let changed = Save::parse(&bytes).unwrap();
            assert_eq!(changed.editable_values(true).unwrap(), scalar_settings);
            assert!(localized_settings(&bytes, bank).unwrap().is_none());
            assert_eq!(localized_settings(&bytes, "CHS_CN").unwrap().unwrap(), SETTINGS);
        }
    }

    #[test]
    fn settings_view_rejects_broken_or_unknown_inputs() {
        assert!(localized_settings(SETTINGS, "JPN_JP").is_err());
        assert!(localized_settings(&SETTINGS[..SETTINGS.len() / 2], "ENG_US").is_err());
        let mut bytes = SETTINGS.to_vec();
        let save = Save::parse(SETTINGS).unwrap();
        let (_, offset) = save.scalar("language").unwrap().unwrap();
        bytes[offset] = 0;
        assert!(localized_settings(&bytes, "ENG_US").is_err());
        let hash = checksum(&bytes[save.data.clone()]);
        bytes[save.data.start - 4..save.data.start].copy_from_slice(&hash.to_le_bytes());
        assert!(localized_settings(&bytes, "ENG_US").is_err());
    }
}
