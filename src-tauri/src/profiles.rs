//! Profiles: a name, a Minecraft version, a mod loader and a game folder of its own (instances\<id>).
//! The list is kept in %APPDATA%\PulseClient\profiles.json. Java, libraries and sounds are shared by all profiles.

use crate::game::{download, pack, GameState};
use crate::settings::data_dir;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{AppHandle, Manager};

/// Guards profiles.json: two quick clicks must not overwrite each other's change.
static LOCK: Mutex<()> = Mutex::new(());

const MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const FABRIC_GAMES: &str = "https://meta.fabricmc.net/v2/versions/game";
const FABRIC_LOADERS: &str = "https://meta.fabricmc.net/v2/versions/loader";
const QUILT_GAMES: &str = "https://meta.quiltmc.org/v3/versions/game";
const QUILT_LOADERS: &str = "https://meta.quiltmc.org/v3/versions/loader";
/// The oldest version a new profile can use. Older ones need Legacy Fabric and old Java tricks (a later step).
const OLDEST: &str = "1.14";
const NAME_MAX: usize = 40;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Profile {
    /// Folder name in instances\ and the key everywhere else. Never changes, also when the profile is renamed.
    pub id: String,
    pub name: String,
    /// Minecraft version
    pub mc: String,
    /// vanilla | fabric | quilt | cleanroom
    pub loader: String,
    /// Loader version, picked when the profile was made. Empty for vanilla and for pack profiles (the pack decides).
    #[serde(default)]
    pub loader_version: String,
    /// Follows the PulseClient pack of this Minecraft version: its mods are installed and kept up to date.
    #[serde(default)]
    pub pack: Option<String>,
}

impl Profile {
    pub fn dir(&self) -> PathBuf {
        data_dir().join("instances").join(&self.id)
    }
    /// What Modrinth calls the mods that run in this profile; empty for vanilla.
    pub fn mod_loaders(&self) -> Vec<&'static str> {
        match self.loader.as_str() {
            "fabric" => vec!["fabric"],
            // Quilt runs most Fabric mods
            "quilt" => vec!["quilt", "fabric"],
            // Cleanroom runs Forge mods for 1.12.2
            "cleanroom" => vec!["forge"],
            _ => vec![],
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct List {
    profiles: Vec<Profile>,
}

fn file() -> PathBuf {
    data_dir().join("profiles.json")
}

/// The two profiles the launcher had before profiles existed. Their folders (instances\26.3, instances\1.12.2) stay where they are.
fn first_list() -> List {
    List {
        profiles: vec![
            Profile { id: "26.3".into(), name: "PulseClient 26.3".into(), mc: "26.3".into(), loader: "fabric".into(), loader_version: String::new(), pack: Some("26.3".into()) },
            Profile { id: "1.12.2".into(), name: "PulseClient 1.12.2".into(), mc: "1.12.2".into(), loader: "cleanroom".into(), loader_version: String::new(), pack: Some("1.12.2".into()) },
        ],
    }
}

fn load() -> List {
    match std::fs::read_to_string(file()) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_else(|_| {
            // a broken file is kept for a look later, and the folders are found again
            let _ = std::fs::rename(file(), file().with_extension("json.broken"));
            rebuild()
        }),
        Err(_) => first_list(),
    }
}

/// Every profile folder keeps a copy of its profile, so a broken profiles.json can be rebuilt without guessing.
const COPY: &str = ".pulseclient-profile.json";

/// After a broken profiles.json: the pack profiles again, plus every folder that has a copy of its profile.
fn rebuild() -> List {
    let mut list = first_list();
    for e in std::fs::read_dir(data_dir().join("instances")).into_iter().flatten().flatten() {
        let Ok(p) = std::fs::read_to_string(e.path().join(COPY)).map_err(|_| ()).and_then(|s| serde_json::from_str::<Profile>(&s).map_err(|_| ())) else { continue };
        if id_ok(&p.id) && p.id == e.file_name().to_string_lossy() && !list.profiles.iter().any(|x| x.id == p.id) {
            list.profiles.push(p);
        }
    }
    list
}

fn keep_copy(p: &Profile) {
    let _ = download::write_atomic(&p.dir().join(COPY), serde_json::to_string_pretty(p).unwrap().as_bytes());
}

fn save(list: &List) -> Result<(), String> {
    download::write_atomic(&file(), serde_json::to_string_pretty(list).unwrap().as_bytes())
}

/// A folder name we made ourselves: letters, digits, dots and dashes, nothing that could leave instances\.
fn id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= 48 && !id.contains("..") && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
}

pub fn get(id: &str) -> Result<Profile, String> {
    load().profiles.into_iter().find(|p| p.id == id).ok_or_else(|| "This profile does not exist anymore.".to_string())
}

fn clean_name(name: &str, list: &List, except: Option<&str>) -> Result<String, String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err("Give the profile a name.".into());
    }
    if name.chars().count() > NAME_MAX {
        return Err(format!("The name can have at most {NAME_MAX} characters."));
    }
    if name.chars().any(char::is_control) {
        return Err("The name has a character that can not be used.".into());
    }
    if list.profiles.iter().any(|p| Some(p.id.as_str()) != except && p.name.to_lowercase() == name.to_lowercase()) {
        return Err("A profile with this name already exists.".into());
    }
    Ok(name)
}

/// "My Utility!" -> "my-utility", unique among the profiles and the folders.
fn new_id(name: &str, list: &List) -> String {
    let mut base = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            base.push(c);
        } else if !base.ends_with('-') && !base.is_empty() {
            base.push('-');
        }
    }
    let mut base: String = base.trim_end_matches('-').chars().take(32).collect();
    base = base.trim_end_matches('-').to_string();
    // names Windows does not allow for folders
    let reserved = ["con", "prn", "aux", "nul"].contains(&base.as_str())
        || ((base.starts_with("com") || base.starts_with("lpt")) && base.len() == 4 && base.as_bytes()[3].is_ascii_digit());
    if base.is_empty() || reserved || !id_ok(&base) {
        base = if base.is_empty() { "profile".into() } else { format!("{base}-profile") };
    }
    let taken = |id: &str| list.profiles.iter().any(|p| p.id == id) || data_dir().join("instances").join(id).exists();
    let mut id = base.clone();
    let mut n = 2;
    while taken(&id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

#[derive(Serialize)]
pub struct VersionInfo {
    id: String,
    /// loaders that exist for this version, in the order the page shows them
    loaders: Vec<&'static str>,
    /// a PulseClient pack exists for this version (with this loader)
    pack: Option<&'static str>,
}

/// Fetches JSON for the "New profile" window and keeps a copy for offline use.
async fn meta(client: &reqwest::Client, url: &str, name: &str) -> Result<Value, String> {
    download::json_cached(client, url, &data_dir().join("meta").join(name)).await.map(|r| r.0)
        .map_err(|_| "Making a profile needs internet once. Try again when you are online.".to_string())
}

fn stable_games(v: &Value) -> HashSet<String> {
    v.as_array().into_iter().flatten().filter(|g| g["stable"] == true).filter_map(|g| g["version"].as_str().map(String::from)).collect()
}

/// Every Minecraft version a new profile can use, newest first, with the loaders it supports.
async fn versions(client: &reqwest::Client) -> Result<Vec<VersionInfo>, String> {
    let manifest = meta(client, MANIFEST, "mojang-versions.json").await?;
    // the loader lists are only extras: without them a version is still offered as vanilla
    let fabric = stable_games(&meta(client, FABRIC_GAMES, "fabric-games.json").await.unwrap_or_default());
    let quilt = stable_games(&meta(client, QUILT_GAMES, "quilt-games.json").await.unwrap_or_default());
    let mut out = vec![];
    for v in manifest["versions"].as_array().into_iter().flatten().filter(|v| v["type"] == "release") {
        let Some(id) = v["id"].as_str() else { continue };
        let mut loaders = vec!["vanilla"];
        if fabric.contains(id) { loaders.push("fabric"); }
        if quilt.contains(id) { loaders.push("quilt"); }
        let pack = pack::get(id).filter(|p| matches!(p.loader, pack::Loader::Fabric(_))).map(|_| "fabric");
        out.push(VersionInfo { id: id.into(), loaders, pack });
        if id == OLDEST {
            break;
        }
    }
    // 1.12.2 only exists as the PulseClient pack with Cleanroom
    out.push(VersionInfo { id: "1.12.2".into(), loaders: vec!["cleanroom"], pack: Some("cleanroom") });
    Ok(out)
}

/// Newest stable loader version (Fabric marks it, Quilt writes betas as "x.y.z-beta.n").
async fn newest_loader(client: &reqwest::Client, loader: &str) -> Result<String, String> {
    let (url, name) = if loader == "fabric" { (FABRIC_LOADERS, "fabric-loaders.json") } else { (QUILT_LOADERS, "quilt-loaders.json") };
    let list = meta(client, url, name).await?;
    list.as_array().into_iter().flatten()
        .find(|l| if loader == "fabric" { l["stable"] == true } else { l["version"].as_str().is_some_and(|v| !v.contains('-')) })
        .and_then(|l| l["version"].as_str().map(String::from))
        .ok_or_else(|| format!("No {} version found. Try again later.", if loader == "fabric" { "Fabric" } else { "Quilt" }))
}

#[tauri::command]
pub fn profiles_list() -> Vec<Profile> {
    let _g = LOCK.lock().unwrap();
    let list = load();
    if !file().exists() {
        let _ = save(&list);
        list.profiles.iter().filter(|p| p.dir().exists()).for_each(keep_copy);
    }
    list.profiles
}

#[tauri::command]
pub async fn profile_options() -> Result<Vec<VersionInfo>, String> {
    versions(&download::client()).await
}

#[tauri::command]
pub async fn profile_create(name: String, mc: String, loader: String, use_pack: bool) -> Result<Profile, String> {
    let client = download::client();
    let info = versions(&client).await?.into_iter().find(|v| v.id == mc).ok_or("This Minecraft version can not be used.")?;
    let loader = info.loaders.iter().find(|l| **l == loader).ok_or("This loader does not exist for this Minecraft version.")?.to_string();
    let use_pack = use_pack || loader == "cleanroom";
    if use_pack && info.pack != Some(loader.as_str()) {
        return Err("The PulseClient pack does not exist for this version and loader.".into());
    }
    let loader_version = if use_pack || loader == "vanilla" { String::new() } else { newest_loader(&client, &loader).await? };

    let _g = LOCK.lock().unwrap();
    let mut list = load();
    let name = clean_name(&name, &list, None)?;
    let p = Profile { id: new_id(&name, &list), name, mc: mc.clone(), loader, loader_version, pack: use_pack.then_some(mc) };
    std::fs::create_dir_all(p.dir()).map_err(|e| format!("Could not make the folder: {e}"))?;
    keep_copy(&p);
    list.profiles.push(p.clone());
    save(&list)?;
    Ok(p)
}

#[tauri::command]
pub fn profile_rename(id: String, name: String) -> Result<Profile, String> {
    let _g = LOCK.lock().unwrap();
    let mut list = load();
    let name = clean_name(&name, &list, Some(&id))?;
    let p = list.profiles.iter_mut().find(|p| p.id == id).ok_or("This profile does not exist anymore.")?;
    p.name = name;
    let p = p.clone();
    save(&list)?;
    keep_copy(&p);
    Ok(p)
}

/// Moves the profile's folder (worlds, settings, mods) to the Recycle Bin, so a wrong click can be undone.
#[tauri::command]
pub fn profile_delete(app: AppHandle, id: String) -> Result<(), String> {
    if app.state::<GameState>().busy() {
        return Err("Close Minecraft first.".into());
    }
    let _g = LOCK.lock().unwrap();
    let mut list = load();
    let i = list.profiles.iter().position(|p| p.id == id).ok_or("This profile does not exist anymore.")?;
    if !id_ok(&id) {
        return Err("This profile can not be deleted here.".into());
    }
    let dir = list.profiles[i].dir();
    if dir.exists() {
        to_recycle_bin(&dir)?;
    }
    list.profiles.remove(i);
    save(&list)
}

#[tauri::command]
pub fn profile_folder(id: String) -> Result<(), String> {
    let p = get(&id)?;
    let dir = p.dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::process::Command::new("explorer").arg(&dir).spawn().map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(windows)]
fn to_recycle_bin(dir: &std::path::Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE, SHFILEOPSTRUCTW,
    };
    // the list of paths ends with two zeros
    let mut from: Vec<u16> = dir.as_os_str().encode_wide().collect();
    from.extend([0, 0]);
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = from.as_ptr();
    // FOF_WANTNUKEWARNING: if the folder is too big for the Recycle Bin, Windows asks before deleting it for good
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING) as _;
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 || op.fAnyOperationsAborted != 0 || dir.exists() {
        return Err("The folder could not be deleted. Close programs that use it, then try again.".into());
    }
    Ok(())
}

#[cfg(not(windows))]
fn to_recycle_bin(dir: &std::path::Path) -> Result<(), String> {
    std::fs::remove_dir_all(dir).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        let list = List::default();
        assert!(new_id("My Utility!", &list).starts_with("my-utility"));
        assert!(new_id("con", &list).starts_with("con-profile"));
        assert!(new_id("COM1", &list).starts_with("com1-profile"));
        assert!(new_id("???", &list).starts_with("profile"));
        assert!(new_id("Ärger über Öl", &list).starts_with("rger-ber-l"));
        assert!(id_ok("26.3") && id_ok("1.12.2") && id_ok("my-utility-2"));
        assert!(!id_ok("..") && !id_ok("../x") && !id_ok("a\\b") && !id_ok("") && !id_ok("-a") && !id_ok("A"));
    }

    #[test]
    fn names() {
        let list = first_list();
        assert_eq!(clean_name("  My   Utility ", &list, None).unwrap(), "My Utility");
        assert!(clean_name("pulseclient 26.3", &list, None).is_err());
        assert!(clean_name("PulseClient 26.3", &list, Some("26.3")).is_ok());
        assert!(clean_name("", &list, None).is_err());
        assert!(clean_name(&"x".repeat(41), &list, None).is_err());
    }
}
