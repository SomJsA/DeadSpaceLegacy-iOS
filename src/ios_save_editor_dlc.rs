/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
//! Shared settings for the three non-consumable modules in Dead Space 1.3.34.
//! The slot's one-time award ledger and inventory are intentionally out of scope.
use super::{bad, checksum, u32_at, Edits, Result, Save, FILE_LIMIT};
use std::collections::HashSet;

const MODULES: [(&str, &str); 3] = [
    ("attack", "dlc_modules/attack/unlocked"),
    ("defense", "dlc_modules/defense/unlocked"),
    ("loot", "dlc_modules/loot/unlocked"),
];

pub(super) fn is_module(path: &str) -> bool {
    MODULES.iter().any(|&(_, key)| path == key)
}

#[derive(Default)]
struct Layout {
    parent: Option<usize>,
    children: [Option<usize>; 3],
    flags: [Option<bool>; 3],
}

impl Save<'_> {
    // Missing dictionaries/flags are normal. Never reinterpret a scalar, an
    // array, or an aliased object as a private writable module dictionary.
    fn module_layout(&self) -> Result<Layout> {
        let mut layout = Layout::default();
        let mut targets = HashSet::from([0usize]);
        let mut child = |object, key: &str| -> Result<Option<usize>> {
            for (name, kind, at) in self.fields(object)? {
                if name != key {
                    continue;
                }
                if kind != 15 {
                    return Err(bad("Expected a module object"));
                }
                let id = u32_at(self.raw, at)? as usize;
                if !targets.insert(id) {
                    return Err(bad("Shared or cyclic module object"));
                }
                return Ok(Some(id));
            }
            Ok(None)
        };
        layout.parent = child(0, "dlc_modules")?;
        let Some(parent) = layout.parent else {
            return Ok(layout);
        };
        for (i, &(name, _)) in MODULES.iter().enumerate() {
            layout.children[i] = child(parent, name)?;
            if let Some(index) = layout.children[i] {
                for (field, kind, at) in self.fields(index)? {
                    if field == "unlocked" {
                        if kind != 9 || self.raw[at] > 1 {
                            return Err(bad("Invalid module flag"));
                        }
                        layout.flags[i] = Some(self.raw[at] != 0);
                    }
                }
            }
        }

        // Reject another entry pointing at the same data, including via an
        // unrelated module. Never let disabling an upgrade also affect a reward.
        let mut offsets = HashSet::new();
        let mut refs = HashSet::new();
        for (index, &entry) in self.objects.iter().enumerate() {
            if !offsets.insert(entry >> 3) {
                return Err(bad("Aliased settings object"));
            }
            if entry & 7 != 1 {
                continue;
            }
            for (_, kind, at) in self.fields(index)? {
                if kind == 15 {
                    let id = u32_at(self.raw, at)? as usize;
                    if id >= self.objects.len()
                        || (targets.contains(&id) && (id == 0 || !refs.insert(id)))
                    {
                        return Err(bad("Invalid or shared settings reference"));
                    }
                }
            }
        }
        Ok(layout)
    }

    pub(super) fn read_modules(&self, values: &mut Edits) -> Result<()> {
        let layout = self.module_layout()?;
        for (i, &(_, key)) in MODULES.iter().enumerate() {
            values.insert(
                key.into(),
                if layout.flags[i] == Some(true) {
                    "1"
                } else {
                    "0"
                }
                .into(),
            );
        }
        Ok(())
    }

    pub(super) fn expand_modules(&self, changes: &Edits) -> Result<Option<Vec<u8>>> {
        for (key, value) in changes {
            if is_module(key) && !matches!(value.as_str(), "0" | "1") {
                return Err(bad("Expected a module switch value of 0 or 1"));
            }
        }
        let layout = self.module_layout()?;
        if layout.flags.iter().all(Option::is_some) {
            return Ok(None);
        }

        // Materialize all three once, defaulting only missing flags to false.
        // Subsequent changes use the original verified in-place scalar writer.
        let mut writer = Writer {
            entries: self.objects.clone(),
            names: self.names.clone(),
            data: self.raw[self.data.clone()].to_vec(),
        };
        let parent = match layout.parent {
            Some(id) => id,
            None => writer.new_child(0, "dlc_modules")?,
        };
        for (i, &(name, _)) in MODULES.iter().enumerate() {
            if layout.flags[i].is_none() {
                let id = match layout.children[i] {
                    Some(id) => id,
                    None => writer.new_child(parent, name)?,
                };
                writer.extend(id, "unlocked", None)?;
            }
        }
        let expanded = writer.finish(self.raw)?;
        let after = Save::parse(&expanded)?.module_layout()?;
        if after.flags != layout.flags.map(|flag| Some(flag.unwrap_or(false))) {
            return Err(bad("Module expansion did not preserve existing values"));
        }
        Ok(Some(expanded))
    }
}

// Grow only the affected dictionaries. OHDR references use indices, so
// moving a later object requires adjusting its table offset, never its ID.
struct Writer<'a> {
    entries: Vec<u32>,
    names: Vec<&'a str>,
    data: Vec<u8>,
}

impl Writer<'_> {
    fn new_child(&mut self, parent: usize, name: &'static str) -> Result<usize> {
        let child = self.entries.len();
        if child >= u16::MAX as usize {
            return Err(bad("Object table full"));
        }
        self.data.resize(self.data.len().next_multiple_of(4), 0);
        self.entries.push(((self.data.len() as u32) << 3) | 1);
        self.data.extend_from_slice(&(4u32 << 16).to_le_bytes());
        self.extend(parent, name, Some(child))?;
        Ok(child)
    }

    fn extend(&mut self, id: usize, name: &'static str, reference: Option<usize>) -> Result<()> {
        let entry = self.entries[id];
        let start = (entry >> 3) as usize;
        let header = u32_at(&self.data, start)?;
        let count = (header & 0xffff) + 1;
        let end = start + (header >> 16) as usize;
        // The last byte of a bool may have no padding. Field headers start
        // on a two-byte boundary, object references on a four-byte boundary.
        let cursor = end.next_multiple_of(2);
        let (kind, value_at, payload) = match reference {
            Some(index) => (
                15u16,
                (cursor + 8).next_multiple_of(4),
                (index as u32).to_le_bytes().to_vec(),
            ),
            None => (9u16, cursor + 8, vec![0]),
        };
        let new_end = value_at + payload.len();
        let size = new_end - start;
        if count > 65535 || size > 65535 {
            return Err(bad("Module object too large"));
        }
        let name_id = if let Some(i) = self.names.iter().position(|&s| s == name) {
            i + 1
        } else {
            if self.names.len() >= 65535 {
                return Err(bad("String table full"));
            }
            self.names.push(name);
            self.names.len()
        };
        let added = (new_end - end).next_multiple_of(4);
        self.data.splice(end..end, std::iter::repeat_n(0, added));
        let data = &mut self.data;
        data[start..start + 4].copy_from_slice(&((size as u32) << 16 | count).to_le_bytes());
        data[cursor..cursor + 2].copy_from_slice(&(name_id as u16).to_le_bytes());
        data[cursor + 2..cursor + 4].copy_from_slice(&kind.to_le_bytes());
        data[cursor + 4..cursor + 8].copy_from_slice(&((value_at - start) as u32).to_le_bytes());
        data[value_at..new_end].copy_from_slice(&payload);
        for other in &mut self.entries {
            if *other >> 3 > entry >> 3 {
                *other += (added as u32) << 3;
            }
        }
        Ok(())
    }

    fn finish(self, raw: &[u8]) -> Result<Vec<u8>> {
        let table: Vec<u8> = self.entries.iter().flat_map(|n| n.to_le_bytes()).collect();
        let mut strings = (self.names.len() as u32).to_le_bytes().to_vec();
        for name in self.names {
            strings.extend_from_slice(&(name.len() as u32).to_le_bytes());
            strings.extend_from_slice(name.as_bytes());
        }
        let mut out = raw[..8].to_vec();
        let mut at = 8;
        while at < raw.len() {
            let tag = &raw[at..at + 4];
            let next = (at + 12 + u32_at(raw, at + 4)? as usize).next_multiple_of(4);
            let payload = match tag {
                b"OHDR" => &table,
                b"STRS" => &strings,
                b"DATA" => &self.data,
                _ => {
                    out.extend_from_slice(&raw[at..next]);
                    at = next;
                    continue;
                }
            };
            out.extend_from_slice(tag);
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&checksum(payload).to_le_bytes());
            out.extend_from_slice(payload);
            out.resize(out.len().next_multiple_of(4), 0);
            at = next;
        }
        if out.len() as u64 > FILE_LIMIT {
            return Err(bad("Settings exceed the size limit"));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{edit_with_swap, localized_settings, read};
    use super::*;
    use std::{fs, path::Path, time::SystemTime};

    const STOCK: &[u8] = include_bytes!("ios_test_saves/settings.sb");

    fn mask_edits(mask: usize) -> Edits {
        MODULES
            .iter()
            .enumerate()
            .map(|(bit, &(_, key))| (key.into(), ((mask >> bit) & 1).to_string()))
            .collect()
    }

    fn change(raw: &[u8], edits: &Edits) -> Vec<u8> {
        let (updated, applied) = Save::parse(raw).unwrap().apply(edits, true).unwrap();
        assert_eq!(applied.len(), edits.len());
        updated
    }

    fn check(raw: &[u8], mask: usize) {
        let sb = Save::parse(raw).unwrap();
        let visible = sb.editable_values(true).unwrap();
        for (key, expected) in mask_edits(mask) {
            assert_eq!(visible[&key], expected);
            let (kind, at) = sb.scalar(&key).unwrap().unwrap();
            assert_eq!(kind, 9);
            assert_eq!(sb.raw[at].to_string(), expected);
        }
    }

    #[test]
    fn stock_three_toggles_and_every_transition() {
        let stock = Save::parse(STOCK).unwrap();
        assert_eq!(stock.scalar("dlc_modules").unwrap(), None);
        let visible = stock.editable_values(true).unwrap();
        for (key, value) in mask_edits(0) {
            assert_eq!(visible[&key], value);
            assert!(!stock.editable_values(false).unwrap().contains_key(&key));
        }
        for from in 0..8 {
            let before = change(STOCK, &mask_edits(from));
            check(&before, from);
            for to in 0..8 {
                let mut diff = mask_edits(to);
                diff.retain(|k, v| v != &mask_edits(from)[k]);
                let after = change(&before, &diff);
                check(&after, to);
                assert_eq!(after.len(), before.len());
                assert_eq!(after, change(STOCK, &mask_edits(to)));
                assert_eq!(change(&after, &mask_edits(from)), before);
                let view = localized_settings(&after, "ENG_US").unwrap().unwrap();
                check(&view, to);
                assert_eq!(localized_settings(&view, "CHS_CN").unwrap().unwrap(), after);
            }
        }
    }

    #[test]
    fn single_switch_and_mixed_changes_preserve_ordinary_settings() {
        let stock = Save::parse(STOCK).unwrap();
        let mut before = stock.editable_values(true).unwrap();
        let mut edits = Edits::from([("sfx_volume".into(), "0.25".into())]);
        let only_sound = change(STOCK, &edits);
        assert_eq!(only_sound.len(), STOCK.len());
        assert_eq!(
            Save::parse(&only_sound)
                .unwrap()
                .scalar("dlc_modules")
                .unwrap(),
            None
        );
        edits.insert(MODULES[2].1.into(), "1".into());
        let changed = change(STOCK, &edits);
        before.extend(edits);
        check(&changed, 4);
        assert_eq!(
            Save::parse(&changed)
                .unwrap()
                .editable_values(true)
                .unwrap(),
            before
        );
        assert_eq!(Save::parse(&changed).unwrap().objects.len(), 5);
    }

    fn builder() -> Writer<'static> {
        let stock = Save::parse(STOCK).unwrap();
        Writer {
            entries: stock.objects,
            names: stock.names,
            data: STOCK[stock.data].to_vec(),
        }
    }

    #[test]
    fn partial_modules_keep_other_rewards_and_existing_flags() {
        let mut w = builder();
        let parent = w.new_child(0, "dlc_modules").unwrap();
        let nodes = w.new_child(parent, "nodes_2").unwrap();
        w.extend(nodes, "unlocked", None).unwrap();
        let attack = w.new_child(parent, "attack").unwrap();
        w.extend(attack, "unlocked", None).unwrap();
        w.new_child(parent, "loot").unwrap(); // Missing only the nested boolean.
        let partial = w.finish(STOCK).unwrap();
        let sb = Save::parse(&partial).unwrap();
        let mut w = Writer {
            entries: sb.objects,
            names: sb.names,
            data: partial[sb.data].to_vec(),
        };
        for idx in [nodes, attack] {
            w.data[(w.entries[idx] >> 3) as usize + 12] = 1;
        }
        let partial = w.finish(STOCK).unwrap();
        let changed = change(&partial, &Edits::from([(MODULES[2].1.into(), "1".into())]));
        check(&changed, 5);
        let off = change(&changed, &mask_edits(0));
        check(&off, 0);
        let save = Save::parse(&off).unwrap();
        let (kind, index) = save
            .scalar("dlc_modules/nodes_2/unlocked")
            .unwrap()
            .unwrap();
        assert_eq!((kind, off[index]), (9, 1));
    }

    #[test]
    fn reject_corrupt_settings_wrong_type_alias_cycles_and_bad_switches() {
        let mut invalid = STOCK.to_vec();
        invalid[110] ^= 1;
        assert!(Save::parse(&invalid).is_err());
        let stock = Save::parse(STOCK).unwrap();
        for value in ["-1", "2", "true", "01", ""] {
            let edits = Edits::from([(MODULES[0].1.into(), value.into())]);
            assert!(stock.apply(&edits, true).is_err());
        }
        for mode in 0..5 {
            let mut w = builder();
            if mode == 0 {
                w.extend(0, "dlc_modules", None).unwrap();
            } else {
                let parent = w.new_child(0, "dlc_modules").unwrap();
                let attack = w.new_child(parent, "attack").unwrap();
                match mode {
                    1 => w.extend(parent, "loot", Some(attack)).unwrap(),
                    2 => w.extend(parent, "nodes_2", Some(attack)).unwrap(),
                    3 => w.extend(attack, "unlocked", Some(0)).unwrap(),
                    _ => w.extend(parent, "loot", Some(100)).unwrap(),
                }
            }
            let malformed = w.finish(STOCK).unwrap();
            let sb = Save::parse(&malformed).unwrap();
            assert!(sb.editable_values(true).is_err());
            assert!(sb.apply(&mask_edits(7), true).is_err());
        }
    }

    #[test]
    fn staged_add_remove_and_backup_are_isolated() {
        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("dlc-{}-{stamp}", std::process::id()));
        let root = dir.join("var");
        let backup = dir.join("backups");
        fs::create_dir(&dir).unwrap();
        fs::create_dir(&root).unwrap();
        assert!(read(&root, 3).unwrap().is_empty());
        assert!(edit_with_swap(&root, &backup, 3, &mask_edits(7), |_, _| unreachable!()).is_err());
        let settings = root.join("settings.sb");
        fs::write(&settings, STOCK).unwrap();
        let checkpoint = include_bytes!("ios_test_saves/00_CheckpointSave.sb");
        for slot in 0..3 {
            fs::write(
                root.join(format!("{slot:02}_CheckpointSave.sb")),
                checkpoint,
            )
            .unwrap();
        }
        let fail = |_: &Path, _: &Path| Err(bad("Test failure before publish"));
        assert!(edit_with_swap(&root, &backup, 3, &mask_edits(7), fail).is_err());
        let mut unknown = mask_edits(7);
        unknown.insert("dlc_modules/unrelated/unlocked".into(), "1".into());
        assert!(edit_with_swap(&root, &backup, 3, &unknown, |_, _| unreachable!()).is_err());
        assert_eq!(fs::read(&settings).unwrap(), STOCK);
        assert_eq!(fs::read_dir(&backup).unwrap().count(), 0);
        let mut seen = HashSet::new();
        for mask in [7, 5, 0, 2, 0] {
            let before = fs::read(&settings).unwrap();
            // Only the APFS directory swap is substituted on a desktop.
            edit_with_swap(&root, &backup, 3, &mask_edits(mask), |live, stage| {
                let tmp = dir.join("swap");
                fs::rename(live, &tmp)?;
                fs::rename(stage, live)?;
                fs::rename(tmp, stage)
            })
            .unwrap();
            check(&fs::read(&settings).unwrap(), mask);
            let fresh = fs::read_dir(&backup)
                .unwrap()
                .map(|v| v.unwrap().path())
                .filter(|p| seen.insert(p.clone()))
                .collect::<Vec<_>>();
            assert_eq!(fresh.len(), 1);
            assert_eq!(fs::read(fresh[0].join("settings.sb")).unwrap(), before);
            for slot in 0..3 {
                let f = format!("{slot:02}_CheckpointSave.sb");
                assert_eq!(fs::read(root.join(&f)).unwrap(), checkpoint);
                assert_eq!(fs::read(fresh[0].join(&f)).unwrap(), checkpoint);
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
