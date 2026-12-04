/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
//! Read and edit the known story scalars in an iOS Dead Space save.
//! Layout, scalar ranges and FNV-1 checksum follow the Android SaveScalarEditor.
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Read, Write},
    ops::Range,
    path::{Path, PathBuf},
};

type Result<T> = io::Result<T>;

const FILE_LIMIT: u64 = 16 * 1024 * 1024;
const FIELDS: [(&str, u32); 3] = [
    ("player/inventory/credits", 9_999_999),
    ("player/inventory/nodes", 99_999),
    ("player/upgrade_level_rig", 4),
];

fn bad(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn u32_at(data: &[u8], at: usize) -> Result<u32> {
    let bytes = data.get(at..).and_then(|tail| tail.first_chunk::<4>())
        .ok_or_else(|| bad("Truncated save number"))?;
    Ok(u32::from_le_bytes(*bytes))
}

fn checksum(data: &[u8]) -> u32 {
    data.iter().fold(0x811c9dc5, |hash: u32, byte| {
        hash.wrapping_mul(0x01000193) ^ u32::from(*byte)
    })
}

struct Save<'a> {
    raw: &'a [u8],
    data: Range<usize>,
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
            let header = raw.get(at..at + 12).ok_or_else(|| bad("Truncated SBIN section"))?;
            let tag: [u8; 4] = header[..4].try_into().unwrap();
            let start = at + 12;
            let size = u32_at(header, 4)? as usize;
            let end = start.checked_add(size).ok_or_else(|| bad("Section size overflow"))?;
            let section = raw.get(start..end).ok_or_else(|| bad("Section outside save"))?;
            if checksum(section) != u32_at(header, 8)? || sections.insert(tag, start..end).is_some() {
                return Err(bad("Invalid SBIN checksum or duplicate section"));
            }
            at = (end + 3) & !3;
            if at > raw.len() {
                return Err(bad("Truncated SBIN padding"));
            }
        }
        let data = sections.remove(b"DATA").ok_or_else(|| bad("Missing DATA section"))?;
        let table = raw.get(sections.remove(b"OHDR").ok_or_else(|| bad("Missing OHDR section"))?).unwrap();
        let strings = raw.get(sections.remove(b"STRS").ok_or_else(|| bad("Missing STRS section"))?).unwrap();
        if table.is_empty() || table.len() % 4 != 0 || table.len() / 4 > 65535 || data.len() < 4 {
            return Err(bad("Invalid save object table"));
        }
        let objects: Vec<_> = table.chunks_exact(4)
            .map(|chunk| u32::from_le_bytes(chunk.try_into().unwrap())).collect();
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
            let end = at.checked_add(size).ok_or_else(|| bad("String size overflow"))?;
            let text = strings.get(at..end).ok_or_else(|| bad("Truncated save string"))?;
            names.push(std::str::from_utf8(text).map_err(|_| bad("Invalid save UTF-8"))?);
            at = end;
        }
        if at != strings.len() {
            return Err(bad("Extra bytes in save string table"));
        }
        Ok(Self { raw, data, objects, boundaries, names })
    }

    fn field(&self, index: usize, name: &str) -> Result<Option<(u16, usize)>> {
        let object = self.objects.get(index).ok_or_else(|| bad("Missing save object"))?;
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
        let mut found = None;
        for _ in 0..count {
            if cursor + 8 > end {
                return Err(bad("Truncated save field"));
            }
            let number = u16::from_le_bytes(data[cursor..cursor + 2].try_into().unwrap());
            let kind = u16::from_le_bytes(data[cursor + 2..cursor + 4].try_into().unwrap());
            let field_name = number.checked_sub(1)
                .and_then(|value| self.names.get(value as usize)).ok_or_else(|| bad("Missing field name"))?;
            if !seen.insert(field_name) {
                return Err(bad("Duplicate field name"));
            }
            let relative = u32_at(data, cursor + 4)? as usize;
            let offset = start.checked_add(relative).ok_or_else(|| bad("Field offset overflow"))?;
            let width = match kind {
                5 | 6 | 10 | 15 => 4,
                9 | 13 => 2,
                _ => return Err(bad("Unsupported save field layout")),
            };
            let stored_width = if kind == 9 { 1 } else { width };
            if offset < cursor + 8 || offset > cursor + 10 || offset + stored_width > end {
                return Err(bad("Field outside save object"));
            }
            if *field_name == name {
                found = Some((kind, self.data.start + offset));
            }
            cursor = offset + width;
        }
        Ok(found)
    }

    fn scalar(&self, key: &str) -> Result<Option<usize>> {
        let mut object = 0;
        let mut parts = key.split('/').peekable();
        let mut visited = HashSet::new();
        while let Some(part) = parts.next() {
            if !visited.insert(object) {
                return Err(bad("Cyclic save object"));
            }
            let Some((kind, offset)) = self.field(object, part)? else { return Ok(None); };
            if parts.peek().is_none() {
                if !matches!(kind, 5 | 6) {
                    return Err(bad("Invalid save scalar"));
                }
                return Ok(Some(offset));
            }
            if kind != 15 {
                return Err(bad("Invalid save reference"));
            }
            object = u32_at(self.raw, offset)? as usize;
        }
        Ok(None)
    }

    fn values(&self) -> Result<[Option<u32>; 3]> {
        let mut values = [None; 3];
        for (index, (key, _)) in FIELDS.iter().enumerate() {
            values[index] = self.scalar(key)?.map(|at| u32_at(self.raw, at)).transpose()?;
        }
        Ok(values)
    }

    fn with_edits(&self, changes: [Option<u32>; 3]) -> Result<(Vec<u8>, u32)> {
        let mut content = self.raw.to_vec();
        let mut applied = 0;
        for (index, ((key, max), change)) in FIELDS.iter().zip(changes).enumerate() {
            let Some(value) = change else { continue; };
            if value > *max {
                return Err(bad("Save value exceeds the supported range"));
            }
            if let Some(offset) = self.scalar(key)? {
                content[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
                applied |= 1 << index;
            }
        }
        let digest = checksum(&content[self.data.clone()]);
        content[self.data.start - 4..self.data.start].copy_from_slice(&digest.to_le_bytes());
        Ok((content, applied))
    }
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

pub(crate) fn read(root: &Path, slot: u8) -> Result<[Option<u32>; 3]> {
    let mut values = [None; 3];
    for name in files(root, slot)? {
        let raw = load(&root.join(name))?;
        for (first, value) in values.iter_mut().zip(Save::parse(&raw)?.values()?) {
            *first = first.or(value);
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
pub(crate) fn edit(root: &Path, backup_root: &Path, slot: u8, changes: [Option<u32>; 3]) -> Result<()> {
    use std::time::{SystemTime, UNIX_EPOCH};
    let mask = changes.iter().enumerate().fold(0, |sum, (index, value)| {
        sum | (u32::from(value.is_some()) << index)
    });
    if mask == 0 {
        return Ok(());
    }
    let paths = files(root, slot)?;
    if paths.is_empty() {
        return Err(bad("This story slot has no saved progress"));
    }
    if !fs::symlink_metadata(root)?.is_dir() {
        return Err(bad("Invalid guest save directory"));
    }
    fs::create_dir_all(backup_root)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?.as_nanos();
    let backup = backup_root.join(format!("slot-{}-{stamp}", slot + 1));
    let stage = backup_root.join(format!(".pending-slot-{}-{stamp}", slot + 1));
    fs::create_dir(&stage)?;
    let result = (|| {
        copy_tree(root, &stage)?;
        let mut written = 0;
        for path in paths {
            let target = stage.join(path);
            let before = load(&target)?;
            let (after, applied) = Save::parse(&before)?.with_edits(changes)?;
            if applied == 0 {
                continue;
            }
            let values = Save::parse(&after)?.values()?;
            for index in 0..changes.len() {
                if applied & (1 << index) != 0 && values[index] != changes[index] {
                    return Err(bad("Edited save could not be verified"));
                }
            }
            let mut file = File::create(target)?;
            file.write_all(&after)?;
            file.sync_all()?;
            written |= applied;
        }
        if written != mask {
            return Err(bad("A selected field is missing in this story slot"));
        }
        swap(root, &stage)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&stage);
    } else if let Err(error) = fs::rename(&stage, &backup) {
        eprintln!("[IOSHost] original saves retained at {}: {error}", stage.display());
    }
    result
}
