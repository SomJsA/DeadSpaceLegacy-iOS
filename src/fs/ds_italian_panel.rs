/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! 1.3.34 uses STORE for the 128x32 hologram cell beside OFFLINE.
//! The Italian label overflows both sides. Point only that record to
//! the game's own short TAB_SHOP label ("Negozio"). Keep BTN_STORE,
//! the tutorial, menu layout, graphics settings and all other banks intact.

use super::{EmbeddedFile, FileLocation, FsNode};
use sha2::{Digest, Sha256};
use std::io::Read;

const MEMBER: &str = "published/stringdata/ITA_IT/deadspace_iphone.bin";
const LEN: usize = 81_992;
const ORIGINAL: &str = "bbe71d75aeead196003b55b200d77a4aace7bb398824977206b1db99124d6cbb";
const FIXED: &str = "20991d7595ecd0302824fcc386ef0b12a88839851a0ddd2750717703aa8a014f";

fn patch(mut bank: Vec<u8>) -> Option<Vec<u8>> {
    // Pin both images. Never apply offsets to another version or a mod.
    if bank.len() != LEN || format!("{:x}", Sha256::digest(&bank)) != ORIGINAL {
        return None;
    }
    // SBIN v2 DATA. Each of the 996 records is key:u16, value:u16, flags:u32.
    const DATA: usize = 156;
    const FIRST: usize = DATA + 36 + 8;
    const STORE: usize = FIRST + 577 * 8;
    const TAB_SHOP: usize = FIRST + 690 * 8;
    bank.copy_within(TAB_SHOP + 2..TAB_SHOP + 4, STORE + 2);
    let checksum = bank[DATA..FIRST + 996 * 8]
        .iter()
        .fold(0x811c9dc5u32, |h, &b| {
            h.wrapping_mul(0x01000193) ^ u32::from(b)
        });
    bank[DATA - 4..DATA].copy_from_slice(&checksum.to_le_bytes());
    (format!("{:x}", Sha256::digest(&bank)) == FIXED).then_some(bank)
}

fn read_bank(reader: impl Read) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take((LEN + 1) as u64).read_to_end(&mut bytes).ok()?;
    patch(bytes)
}

pub(super) fn mount(bundle: &mut FsNode, bundle_id: &str) {
    if bundle_id != "com.ea.deadspace.bv" {
        return;
    }
    let mut node = bundle;
    for component in MEMBER.split('/') {
        let FsNode::Directory { children, .. } = node else {
            return;
        };
        let Some(child) = children.get_mut(component) else {
            return;
        };
        node = child;
    }
    let FsNode::File {
        location,
        writeable: false,
    } = node
    else {
        return;
    };
    let bytes = match location {
        FileLocation::Path(path) => std::fs::File::open(path).ok().and_then(read_bank),
        FileLocation::IpaFileRef(file) => read_bank(file.open()),
        FileLocation::EmbeddedFile(file) => read_bank(file.as_ref()),
        FileLocation::ResourceFilePath(_) => None,
    };
    if let Some(bytes) = bytes {
        *location = FileLocation::EmbeddedFile(EmbeddedFile::Owned(bytes.into()));
        log!("[DSpanel] mounted Italian STORE short label for 1.3.34");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_modified_and_truncated_banks_are_untouched() {
        for len in [0, 1, 4_819, LEN - 1, LEN, LEN + 1] {
            assert!(read_bank(vec![0u8; len].as_slice()).is_none());
        }
    }

    #[test]
    fn oversized_input_read_is_bounded() {
        let mut input = std::io::Cursor::new(vec![0u8; LEN * 2]);
        assert!(read_bank(&mut input).is_none());
        assert_eq!(input.position(), (LEN + 1) as u64);
    }
}
