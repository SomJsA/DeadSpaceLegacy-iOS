/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
//! Immutable IPA and marker import, derived from the R0.9 desktop launcher.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    error::Error,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use zip::ZipArchive;

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

const EXE_SHA: &str = "4732db2574300a5407b783c72e0caa6002e961441379cbb86ef5780fa06d36f0";
const PLIST_SHA: &str = "90fdce9a5b90f84a39156050c1011d36168357085e466fa268821b6ea03010b5";
const IPA_LIMIT: u64 = 2 * 1024 * 1024 * 1024;
const MANIFEST_LIMIT: u64 = 16 * 1024 * 1024;
pub(crate) const TIERS: [&str; 3] = ["2", "4", "6"];

fn digest(reader: &mut impl Read) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(reader, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn safe_path(name: &str) -> Result<&Path> {
    let path = Path::new(name);
    if name.is_empty()
        || name.contains(['\\', ':'])
        || name.chars().any(char::is_control)
        || name.split('/').any(|part| matches!(part, "" | "." | ".."))
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(format!("Unsafe resource archive path: {name}").into());
    }
    Ok(path)
}

pub(crate) fn inspect_ipa(path: &Path) -> Result<()> {
    let mut zip = ZipArchive::new(File::open(path)?)?;
    let mut names = HashSet::new();
    let mut plists = Vec::new();
    let mut published = Vec::new();
    let mut high = Vec::new();
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        let name = entry.name();
        if !names.insert(name.to_ascii_lowercase()) {
            return Err("Duplicate IPA entries".into());
        }
        if name.starts_with("Payload/")
            && name.ends_with(".app/Info.plist")
            && name.matches('/').count() == 2
        {
            plists.push(name.to_owned());
        }
        if entry.size() != 0 {
            if let Some((prefix, _)) = name.split_once("/published/") {
                published.push(prefix.to_owned());
            }
            if let Some((prefix, _)) = name.split_once("/published_ipad2/") {
                high.push(prefix.to_owned());
            }
        }
    }
    let [plist] = plists.as_slice() else {
        return Err("The IPA must contain exactly one game application".into());
    };
    let prefix = plist.trim_end_matches("/Info.plist");
    if !published.iter().any(|item| item == prefix) || !high.iter().any(|item| item == prefix) {
        return Err("The IPA is missing the original game resources".into());
    }
    let mut member = zip.by_name(plist)?;
    if member.size() > 1024 * 1024 || digest(&mut member)? != PLIST_SHA {
        return Err("Select the original Dead Space 1.3.34 IPA".into());
    }
    drop(member);
    let mut member = zip.by_name(&format!("{prefix}/Dead Space"))?;
    if member.size() > 128 * 1024 * 1024 || digest(&mut member)? != EXE_SHA {
        return Err("Select the original Dead Space 1.3.34 IPA".into());
    }
    Ok(())
}

fn read_manifest(zip: &mut ZipArchive<File>) -> Result<(Value, String)> {
    let entry = zip.by_name("vandal.json")?;
    if entry.size() > MANIFEST_LIMIT {
        return Err("Marker manifest is too large".into());
    }
    let mut bytes = Vec::new();
    entry.take(MANIFEST_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MANIFEST_LIMIT {
        return Err("Marker manifest is too large".into());
    }
    let value: Value = serde_json::from_slice(&bytes)?;
    if value["schema"].as_u64() != Some(1) || value["kind"] != "deadspace-vandal-marker" {
        return Err("Unsupported vandal.marker format".into());
    }
    let mut seen = HashSet::new();
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        let name = entry.name().trim_end_matches('/');
        safe_path(name)?;
        if !seen.insert(name.to_ascii_lowercase())
            || entry
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            return Err("Marker has duplicate or linked entries".into());
        }
    }
    let identity = format!("{:x}", Sha256::digest(&bytes));
    Ok((value, identity))
}

pub fn marker_tiers(path: &Path) -> Result<Vec<&'static str>> {
    let (value, _) = read_manifest(&mut ZipArchive::new(File::open(path)?)?)?;
    Ok(TIERS
        .into_iter()
        .filter(|tier| value["texture_tiers"].get(*tier).is_some())
        .collect())
}

fn install_marker(path: &Path, stage: &Path, tier: &str) -> Result<String> {
    let mut zip = ZipArchive::new(File::open(path)?)?;
    let (manifest, id) = read_manifest(&mut zip)?;
    let ipa = manifest["game"]["ipa_path"]
        .as_str()
        .ok_or("Marker has no IPA path")?;
    safe_path(ipa)?;
    let entries = manifest["entries"]
        .as_array()
        .ok_or("Marker has no file inventory")?;
    let prefix = format!("payload/texture-packs/{tier}/");
    if tier != "original"
        && (!TIERS.contains(&tier) || manifest["texture_tiers"].get(tier).is_none())
    {
        return Err(format!("Marker does not contain the {tier}x tier").into());
    }
    let mut seen = HashSet::new();
    let mut copied_ipa = false;
    for entry in entries {
        let name = entry["path"].as_str().ok_or("Marker entry has no path")?;
        safe_path(name)?;
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err("Marker inventory contains duplicate paths".into());
        }
        let (destination, limit) = if name == ipa && entry["role"] == "ipa" {
            copied_ipa = true;
            (stage.join("DeadSpace.ipa"), IPA_LIMIT)
        } else if tier != "original" && entry["role"] == "texture" && name.starts_with(&prefix) {
            (
                stage
                    .join("textures")
                    .join(safe_path(&name[prefix.len()..])?),
                IPA_LIMIT,
            )
        } else {
            continue;
        };
        let size = entry["size"].as_u64().ok_or("Marker entry has no size")?;
        let mut archive_entry = zip.by_name(name)?;
        if archive_entry.is_dir() || archive_entry.size() != size || size > limit {
            return Err(format!("Invalid marker entry size: {name}").into());
        }
        fs::create_dir_all(destination.parent().unwrap())?;
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .open(&destination)?;
        let copied = io::copy(&mut (&mut archive_entry).take(size + 1), &mut file)?;
        drop(file);
        if copied != size
            || entry["sha256"].as_str() != Some(digest(&mut File::open(&destination)?)?.as_str())
        {
            return Err(format!("Marker SHA-256 mismatch: {name}").into());
        }
        // Read to EOF even for an empty file so the ZIP CRC is checked.
        if archive_entry.read(&mut [0_u8; 1])? != 0 {
            return Err(format!("Marker entry exceeds its declared size: {name}").into());
        }
    }
    if !copied_ipa {
        return Err("Marker is missing the IPA from its manifest".into());
    }
    if tier != "original" && !has_textures(&stage.join("textures")) {
        return Err("Texture tier is missing PACK.json or PNG files".into());
    }
    Ok(format!("{id}-{tier}"))
}

pub fn has_textures(path: &Path) -> bool {
    path.join("PACK.json").is_file()
        && fs::read_dir(path).is_ok_and(|entries| {
            entries
                .filter_map(std::result::Result::ok)
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "png"))
        })
}

pub fn import(path: &Path, root: &Path, tier: &str) -> Result<String> {
    let marker = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("marker"));
    if !marker
        && !path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("ipa"))
    {
        return Err("Select a 1.3.34 IPA or vandal.marker".into());
    }
    let content = root.join("launcher-content");
    fs::create_dir_all(&content)?;
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let stage = content.join(format!(".import-{}-{nonce}", std::process::id()));
    fs::create_dir(&stage)?;
    let _cleanup = Staging(&stage);

    let destination_ipa = stage.join("DeadSpace.ipa");
    let id = if marker {
        install_marker(path, &stage, tier)?
    } else {
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        if tier != "original" || size > IPA_LIMIT {
            return Err("Invalid direct IPA import".into());
        }
        {
            let mut output = File::options()
                .create_new(true)
                .write(true)
                .open(&destination_ipa)?;
            if io::copy(&mut (&mut file).take(size + 1), &mut output)? != size {
                return Err("Source IPA changed during import".into());
            }
        }
        digest(&mut File::open(&destination_ipa)?)?
    };
    inspect_ipa(&destination_ipa)?;
    let destination = content.join(&id);
    if destination.exists() {
        inspect_ipa(&destination.join("DeadSpace.ipa"))?;
        if marker && tier != "original" && !has_textures(&destination.join("textures")) {
            return Err("The existing marker installation is incomplete".into());
        }
    } else {
        fs::rename(&stage, &destination)?;
    }
    Ok(id)
}

pub fn read_settings(root: &Path) -> Result<Value> {
    match fs::read(root.join("launcher-settings.json")) {
        Ok(bytes) => {
            let data: Value = serde_json::from_slice(&bytes)?;
            if !data.is_object() {
                return Err("Invalid launcher settings".into());
            }
            Ok(data)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(json!({})),
        Err(error) => Err(error.into()),
    }
}

pub fn write_settings(root: &Path, settings: &Value) -> Result<()> {
    let next = root.join(format!(".launcher-settings-{}.tmp", std::process::id()));
    let mut file = File::options().create_new(true).write(true).open(&next)?;
    let update = (|| -> Result<()> {
        serde_json::to_writer_pretty(&mut file, settings)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&next, root.join("launcher-settings.json"))?;
        Ok(())
    })();
    if update.is_err() {
        let _ = fs::remove_file(next);
    }
    update
}

fn installed(root: &Path, settings: &Value) -> Result<PathBuf> {
    let id = settings["resource"]
        .as_str()
        .ok_or("Import game resources first")?;
    let (hash, tier) = id.split_once('-').unwrap_or((id, "original"));
    if hash.len() != 64
        || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        || (tier != "original" && !TIERS.contains(&tier))
    {
        return Err("Invalid installed resource record".into());
    }
    let location = root.join("launcher-content").join(id);
    if !location.join("DeadSpace.ipa").is_file() {
        return Err("Installed IPA is missing. Import the source again".into());
    }
    Ok(location)
}

struct Staging<'a>(&'a Path);
impl Drop for Staging<'_> {
    fn drop(&mut self) {
        if self.0.is_dir() {
            let _ = fs::remove_dir_all(self.0);
        }
    }
}


#[derive(Clone, Debug)]
pub struct TexturePack {
    pub path: PathBuf,
    pub tier: &'static str,
}

#[derive(Clone, Debug)]
pub struct LaunchResource {
    pub ipa: PathBuf,
    pub textures: Option<TexturePack>,
}

fn texture_tier(value: &str) -> Option<&'static str> {
    TIERS.into_iter().find(|tier| *tier == value)
}

pub(crate) fn bundled(app: &Path) -> Result<Option<LaunchResource>> {
    let base = app.join("BundledGame");
    let metadata = match fs::metadata(base.join("manifest.json")) {
        Ok(metadata) if metadata.is_file() && metadata.len() <= MANIFEST_LIMIT => metadata,
        Ok(_) => return Err("Invalid bundled game manifest".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let file = File::open(base.join("manifest.json"))?;
    let manifest: Value = serde_json::from_reader(file.take(metadata.len()))?;
    if manifest["schema"].as_u64() != Some(1) {
        return Err("Unsupported bundled game manifest".into());
    }

    let ipa = base.join("DeadSpace.ipa");
    let bytes = fs::metadata(&ipa)?;
    if !bytes.is_file() || bytes.len() == 0 || manifest["ipa"]["size"].as_u64() != Some(bytes.len()) {
        return Err("The included 1.3.34 IPA is incomplete".into());
    }
    let textures = match manifest["edition"].as_str() {
        Some("DATA") if manifest["texture_tier"].is_null() => None,
        Some("HD") => {
            let tier = manifest["texture_tier"].as_str().and_then(texture_tier)
                .ok_or("Invalid included texture tier")?;
            let path = base.join("textures");
            if !has_textures(&path) {
                return Err("The included HD textures are incomplete".into());
            }
            Some(TexturePack { path, tier })
        }
        _ => return Err("Unknown bundled game edition".into()),
    };
    Ok(Some(LaunchResource { ipa, textures }))
}

/// Read the explicitly selected import, or retain compatibility with a
/// pristine IPA already placed in the app's Documents directory.
pub fn selected(root: &Path) -> Result<Option<LaunchResource>> {
    local_resource(root, &read_settings(root)?)
}

fn local_resource(root: &Path, settings: &Value) -> Result<Option<LaunchResource>> {
    if let Some(id) = settings["resource"].as_str() {
        let location = installed(root, settings)?;
        let textures = id.split_once('-').and_then(|(_, tier)| texture_tier(tier))
            .and_then(|tier| {
                let path = location.join("textures");
                has_textures(&path).then_some(TexturePack { path, tier })
            });
        return Ok(Some(LaunchResource { ipa: location.join("DeadSpace.ipa"), textures }));
    }
    if settings.get("resource").is_some() {
        return Err("Invalid installed resource record".into());
    }
    let ipa = root.join("DeadSpace.ipa");
    Ok(ipa.is_file().then_some(LaunchResource { ipa, textures: None }))
}

pub(crate) fn selected_for_host(root: &Path, included: Option<&LaunchResource>) -> Result<Option<LaunchResource>> {
    let settings = read_settings(root)?;
    let choose_local = match settings["resource_mode"].as_str() {
        Some("local") => true,
        Some("included") => false,
        _ => settings.get("resource").is_some(),
    };
    if let Some(included) = included.filter(|_| !choose_local) {
        return Ok(Some(included.clone()));
    }
    Ok(local_resource(root, &settings)?.or_else(|| included.cloned()))
}

pub(crate) fn choose_source(root: &Path, included: Option<&LaunchResource>, use_included: bool) -> Result<LaunchResource> {
    let mut settings = read_settings(root)?;
    let resource = if use_included {
        included.cloned().ok_or("This App does not contain a bundled game")?
    } else {
        local_resource(root, &settings)?.ok_or("Import game resources first")?
    };
    settings["resource_mode"] = json!(if use_included { "included" } else { "local" });
    write_settings(root, &settings)?;
    Ok(resource)
}

pub fn import_selected(path: &Path, root: &Path, preferred: &str) -> Result<LaunchResource> {
    let tier = if path.extension().is_some_and(|value| value.eq_ignore_ascii_case("marker")) {
        let supported = marker_tiers(path)?;
        if preferred != "original" && !supported.contains(&preferred) {
            return Err(format!("This marker does not contain the requested {preferred}× texture tier").into());
        }
        preferred
    } else {
        "original"
    };
    let resource = import(path, root, tier)?;
    write_settings(root, &json!({"resource": resource, "resource_mode": "local"}))?;
    selected(root)?.ok_or_else(|| "The newly imported resource is missing".into())
}
