/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Optional local cosmetic textures for the original four RIG meshes.
//! Identify the *uploaded* image, never its GL handle or an archive path.
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const LIMIT: u64 = 32 * 1024 * 1024;
const MAX_SIDE: u32 = if cfg!(any(target_os = "ios", target_os = "android")) {
    2048
} else {
    4096
};

fn file(key: u32) -> Option<&'static str> {
    Some(match key {
        0xdf69_3524 | 0x24be_c7ad => "suit-01.png",
        0xcb3a_490c | 0x6884_6e89 => "suit-02.png",
        0x2a74_27ca | 0xfd2a_5362 => "suit-03.png",
        0x35e0_bc22 | 0xdd43_19a1 => "suit-04.png",
        0x8324_d033 => "suit-01-spec.png",
        0xf28a_c456 => "suit-02-spec.png",
        0xe2b2_044f => "suit-03-spec.png",
        0x9e85_096f => "suit-04-spec.png",
        _ => return None,
    })
}

pub(crate) fn candidates(key: u32, stem: &str) -> impl Iterator<Item = (PathBuf, bool)> {
    let rig = file(key).and_then(|name| {
        if std::env::var("TOUCHHLE_DS_RIG_SKINS").as_deref() == Ok("0") {
            return None;
        }
        Some((
            crate::paths::user_data_base_path()
                .join("RigSkins")
                .join(name),
            true,
        ))
    });
    let existing = std::env::var("TOUCHHLE_DS_TEX_OVERRIDE")
        .ok()
        .map(|directory| {
            let dir = Path::new(&directory);
            let name = format!("{}.png", stem);
            [
                (dir.join(format!("{key:08x}.png")), false),
                (dir.join(&name), false),
                (dir.join("png").join(name), false),
            ]
        });
    rig.into_iter().chain(existing.into_iter().flatten())
}

// This small optional layer never reads pack manifests, archive paths, scripts,
// or save data. Bound encoded size AND decoded memory before calling stb_image.
fn side(bytes: &[u8]) -> Option<u32> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
        || !bytes.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82")
        || bytes.len() < 57
    {
        return None;
    }
    let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    if w != h
        || !w.is_power_of_two()
        || !(256..=MAX_SIDE).contains(&w)
        || bytes[24] != 8
        || !matches!(bytes[25], 2 | 6)
        || bytes[26..29] != [0, 0, 0]
    {
        return None;
    }
    let mut data = false;
    let mut at = 33usize;
    while at + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize;
        let kind = bytes.get(at + 4..at + 8)?;
        let end = at.checked_add(len)?.checked_add(12)?;
        if end > bytes.len() {
            return None;
        }
        match kind {
            b"IDAT" => data |= len != 0,
            b"IEND" if data && len == 0 && end == bytes.len() => return Some(w),
            b"acTL" | b"fcTL" | b"fdAT" | b"CgBI" | b"IHDR" | b"IEND" => return None,
            _ => {}
        }
        at = end;
    }
    None
}

fn ordinary(path: &Path, dir: bool) -> io::Result<u64> {
    let meta = path.symlink_metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    if if dir {
        !meta.is_dir()
    } else {
        !meta.is_file() || meta.len() > LIMIT
    } {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(meta.len())
}

pub(crate) fn read(path: &Path, rig: bool) -> io::Result<Vec<u8>> {
    if !rig {
        return std::fs::read(path);
    }
    let result: io::Result<Vec<u8>> = (|| {
        ordinary(path.parent().ok_or(io::ErrorKind::InvalidInput)?, true)?;
        let size = ordinary(path, false)?;
        let mut bytes = Vec::with_capacity(size as usize);
        std::fs::File::open(path)?
            .take(size + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 != size || side(&bytes).is_none() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(bytes)
    })();
    if let Err(ref error) = result {
        if error.kind() != io::ErrorKind::NotFound {
            echo!(
                "[DSrigSkin] invalid {:?}, using next texture source",
                path.file_name()
            );
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_are_fixed() {
        assert_eq!(file(0xdd43_19a1), Some("suit-04.png"));
        assert_eq!(file(0x35e0_bc22), file(0xdd43_19a1));
        assert_eq!(file(0x9e85_096f), Some("suit-04-spec.png"));
        assert!(file(0).is_none());
    }
    #[test]
    fn malformed_and_oversized_headers_never_reach_decoder() {
        let mut b=b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x04\0\0\0\x04\0\x08\x02\0\0\0\0\0\0\0\0\0\0\x01IDAT\0\0\0\0\0\0\0\0\0IEND\xaeB\x60\x82".to_vec();
        assert_eq!(side(&b), Some(1024));
        for n in 0..b.len() {
            assert_eq!(side(&b[..n]), None);
        }
        for (idx, value) in [
            (0, 0),
            (19, 1),
            (24, 16),
            (25, 3),
            (28, 1),
            (34, 255),
            (39, 0),
        ] {
            let previous = b[idx];
            b[idx] = value;
            assert_eq!(side(&b), None);
            b[idx] = previous;
        }
        b[18] = 0x20;
        b[22] = 0x20;
        assert!(side(&b).is_none());
    }
}
