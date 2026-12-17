//! The Mods tab: switch mods on and off, search Modrinth, install mods with everything they need, remove them.
//! What the player changed is kept in instances/<profile>/.pulseclient-mods.json; a mod that is off is "x.jar.disabled".

use super::download::{self, Job};
use super::pack::{self, Pack};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

const API: &str = "https://api.modrinth.com/v2";
/// Guards the state file: two quick clicks must not overwrite each other's change.
static STATE: Mutex<()> = Mutex::new(());

/// A mod the player installed from Modrinth.
#[derive(Serialize, Deserialize, Clone)]
pub struct Own {
    id: String,
    title: String,
    desc: String,
    icon: Option<String>,
    version: String,
    file: String,
    /// project ids of the mods it needs
    #[serde(default)]
    needs: Vec<String>,
    /// installed only because another mod needs it; leaves together with that mod
    #[serde(default)]
    dep: bool,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct State {
    /// Modrinth project ids, or "file:<name>" for jars the player put into the folder
    pub off: Vec<String>,
    own: Vec<Own>,
}

fn load(inst: &Path) -> State {
    std::fs::read_to_string(inst.join(".pulseclient-mods.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save(inst: &Path, s: &State) -> Result<(), String> {
    download::write_atomic(&inst.join(".pulseclient-mods.json"), serde_json::to_string_pretty(s).unwrap().as_bytes())
}

pub fn off_list(inst: &Path) -> Vec<String> {
    load(inst).off
}

fn disabled(jar: &Path) -> PathBuf {
    let mut s = jar.as_os_str().to_owned();
    s.push(".disabled");
    s.into()
}

/// Gives the jar the name that fits (x.jar or x.jar.disabled) and returns that name. Fails while the game has it open.
pub fn place(jar: &Path, on: bool) -> std::io::Result<PathBuf> {
    let (want, other) = if on { (jar.to_path_buf(), disabled(jar)) } else { (disabled(jar), jar.to_path_buf()) };
    if other.exists() {
        if want.exists() { std::fs::remove_file(&other)? } else { std::fs::rename(&other, &want)? }
    }
    Ok(want)
}

/// Before a start: switches the player made while the game was running.
pub fn apply(inst: &Path) {
    let s = load(inst);
    for m in &s.own {
        let _ = place(&inst.join("mods").join(&m.file), !s.off.contains(&m.id));
    }
}

/// A Modrinth id or slug, so nothing else can end up in the address.
fn id_ok(id: &str) -> Result<(), String> {
    if !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || "-_!.+".contains(c)) { Ok(()) } else { Err("Unknown mod.".into()) }
}

/// A plain jar file name without any folder.
fn file_ok(f: &str) -> bool {
    f.ends_with(".jar") && !f.starts_with('.') && !f.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) && !f.contains("..")
}

/// Everything a mods command needs to know about the profile.
struct Ctx {
    /// the PulseClient pack the profile follows, if any
    pack: Option<&'static Pack>,
    inst: PathBuf,
    /// Minecraft version
    mc: String,
    /// what Modrinth calls the loaders whose mods run here
    loaders: Vec<&'static str>,
}

impl Ctx {
    fn file_of(&self, id: &str) -> Option<String> {
        self.pack.and_then(|p| p.file_of(id))
    }
}

fn ctx(profile: &str) -> Result<Ctx, String> {
    let p = crate::profiles::get(profile)?;
    let loaders = p.mod_loaders();
    if loaders.is_empty() {
        return Err("Vanilla has no mods. Make a profile with Fabric or Quilt to add mods.".into());
    }
    let pack = match &p.pack {
        Some(id) => Some(pack::get(id).ok_or("This PulseClient pack is not in this launcher version.")?),
        None => None,
    };
    Ok(Ctx { pack, inst: p.dir(), mc: p.mc, loaders })
}

async fn get(client: &Client, path: &str, params: &[(&str, String)]) -> Result<Value, String> {
    let url = url::Url::parse_with_params(&format!("{API}/{path}"), params).map_err(|e| e.to_string())?;
    let res = client.get(url).send().await.map_err(|_| "offline".to_string())?;
    if !res.status().is_success() {
        return Err(format!("Modrinth did not answer as expected ({}).", res.status().as_u16()));
    }
    serde_json::from_str(&res.text().await.map_err(|_| "offline".to_string())?).map_err(|e| e.to_string())
}

/// What the page needs to draw the list: switched-off ids, mods from Modrinth, and jars from the folder.
#[tauri::command]
pub fn mods_state(profile: String) -> Result<Value, String> {
    let c = ctx(&profile)?;
    let inst = c.inst;
    let dir = inst.join("mods");
    let _guard = STATE.lock().unwrap();
    let mut s = load(&inst);
    // mods the player deleted in the folder are gone
    let before = s.own.len();
    s.own.retain(|m| dir.join(&m.file).exists() || disabled(&dir.join(&m.file)).exists());
    if s.own.len() != before {
        save(&inst, &s)?;
    }
    let known = c.pack.map(|p| p.mod_files()).unwrap_or_default();
    let mut local = vec![];
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let jar = name.strip_suffix(".disabled").unwrap_or(&name).to_string();
        if jar.ends_with(".jar") && !known.contains(&jar) && !s.own.iter().any(|m| m.file == jar) && !pack::installed_by_pack(&inst, &jar) {
            local.push(json!({ "file": jar, "on": name == jar }));
        }
    }
    Ok(json!({ "off": s.off, "own": s.own, "local": local }))
}

/// Returns false when the game has the file open: the switch then works from the next start on.
#[tauri::command]
pub fn mod_switch(profile: String, id: String, on: bool) -> Result<bool, String> {
    let c = ctx(&profile)?;
    let inst = &c.inst;
    let _guard = STATE.lock().unwrap();
    let mut s = load(inst);
    if let Some(file) = id.strip_prefix("file:") {
        if !file_ok(file) { return Err("Unknown mod.".into()); }
        return place(&inst.join("mods").join(file), on).map(|_| true).map_err(|_| "Close Minecraft first.".into());
    }
    id_ok(&id)?;
    s.off.retain(|x| *x != id);
    if !on { s.off.push(id.clone()); }
    save(inst, &s)?;
    let file = s.own.iter().find(|m| m.id == id).map(|m| m.file.clone()).or(c.file_of(&id));
    Ok(file.is_none_or(|f| place(&inst.join("mods").join(f), on).is_ok()))
}

#[tauri::command]
pub async fn mod_search(profile: String, query: String) -> Result<Value, String> {
    let c = ctx(&profile)?;
    let q = query.trim().to_string();
    // inner lists are "or": a Quilt profile finds Quilt and Fabric mods
    let loaders: Vec<String> = c.loaders.iter().map(|l| format!("categories:{l}")).collect();
    let mut facets = json!([[format!("versions:{}", c.mc)], loaders, ["project_type:mod"], ["client_side:required", "client_side:optional"]]);
    if q.is_empty() {
        // "Popular": libraries come along by themselves when a mod needs them
        facets.as_array_mut().unwrap().push(json!(["categories!=library"]));
    }
    let index = if q.is_empty() { "downloads" } else { "relevance" };
    let r = get(&download::client(), "search", &[("query", q), ("limit", "40".into()), ("index", index.into()), ("facets", facets.to_string())]).await?;
    Ok(r["hits"].as_array().into_iter().flatten()
        .map(|h| json!({ "id": h["project_id"], "title": h["title"], "desc": h["description"], "icon": h["icon_url"] })).collect())
}

/// Installs the newest fitting version and every mod it needs. Returns the titles of the needed mods that came along.
#[tauri::command]
pub async fn mod_install(profile: String, id: String) -> Result<Vec<String>, String> {
    let c = ctx(&profile)?;
    let (inst, version) = (&c.inst, c.mc.as_str());
    let client = download::client();
    let have = load(inst);
    let mut queue: Vec<(String, Option<Value>)> = vec![(id.clone(), None)];
    let (mut new, mut jobs, mut turn_on): (Vec<Own>, Vec<Job>, Vec<String>) = (vec![], vec![], vec![]);
    let mut skipped: Vec<String> = vec![];
    while let Some((pid, fixed)) = queue.pop() {
        id_ok(&pid)?;
        if new.iter().any(|m| m.id == pid) { continue; }
        if c.file_of(&pid).is_some() || have.own.iter().any(|m| m.id == pid) {
            turn_on.push(pid);
            continue;
        }
        if new.len() >= 30 { return Err("This mod needs too many other mods.".into()); }
        let project = get(&client, &format!("project/{pid}"), &[]).await?;
        let title = project["title"].as_str().unwrap_or(&pid).to_string();
        // one download for several loaders also lists what only the other loaders need (Zoomify: KotlinLangForge)
        if pid != id && project["loaders"].as_array().is_some_and(|l| !l.iter().any(|x| c.loaders.iter().any(|y| x == y))) {
            skipped.push(pid);
            continue;
        }
        let v = match fixed {
            Some(v) => v,
            None => {
                let list = get(&client, &format!("project/{pid}/version"), &[
                    ("loaders", json!(c.loaders).to_string()), ("game_versions", json!([version]).to_string()),
                ]).await?;
                let list = list.as_array().cloned().unwrap_or_default();
                // newest first; a finished release wins over a beta
                list.iter().find(|v| v["version_type"] == "release").or(list.first()).cloned()
                    .ok_or(format!("{title} has no version for Minecraft {version}."))?
            }
        };
        let files = v["files"].as_array().cloned().unwrap_or_default();
        let f = files.iter().find(|f| f["primary"] == true).or(files.first()).ok_or(format!("{title} has no file."))?;
        let name = f["filename"].as_str().filter(|n| file_ok(n)).ok_or(format!("{title} has no usable file."))?.to_string();
        let mut needs = vec![];
        for d in v["dependencies"].as_array().into_iter().flatten() {
            let (p, ver) = (d["project_id"].as_str(), d["version_id"].as_str());
            match d["dependency_type"].as_str() {
                Some("required") => {
                    let (p, fixed) = match (p, ver) {
                        (Some(p), _) => (p.to_string(), None),
                        (None, Some(ver)) => {
                            id_ok(ver)?;
                            let v = get(&client, &format!("version/{ver}"), &[]).await?;
                            (v["project_id"].as_str().unwrap_or_default().to_string(), Some(v))
                        }
                        _ => continue,
                    };
                    needs.push(p.clone());
                    queue.push((p, fixed));
                }
                // only a clash with the whole mod counts, not with one old version of it
                Some("incompatible") if ver.is_none() => {
                    let Some(p) = p.filter(|p| !have.off.iter().any(|o| o == p)) else { continue };
                    let other = have.own.iter().find(|m| m.id == p).map(|m| m.title.clone()).or(c.file_of(p));
                    if let Some(other) = other { return Err(format!("{title} does not work together with {other}.")); }
                }
                _ => {}
            }
        }
        jobs.push(Job {
            url: f["url"].as_str().filter(|u| u.starts_with("https://cdn.modrinth.com/")).ok_or(format!("{title} has no usable file."))?.into(),
            dest: inst.join("mods").join(&name),
            sha1: Some(f["hashes"]["sha1"].as_str().ok_or(format!("{title} has no checksum."))?.into()),
            size: f["size"].as_u64(),
        });
        new.push(Own {
            dep: pid != id, title, needs, file: name,
            desc: project["description"].as_str().unwrap_or_default().into(),
            icon: project["icon_url"].as_str().map(String::from),
            version: v["version_number"].as_str().unwrap_or_default().into(),
            id: pid,
        });
    }
    for m in &mut new { m.needs.retain(|n| !skipped.contains(n)); }
    download::run(&client, jobs, &AtomicBool::new(false), |_, _| {}).await?;

    let _guard = STATE.lock().unwrap();
    let mut s = load(inst);
    for m in &new { if !s.own.iter().any(|o| o.id == m.id) { s.own.push(m.clone()); } }
    s.off.retain(|o| !turn_on.contains(o) && !new.iter().any(|m| m.id == *o));
    save(inst, &s)?;
    for p in &turn_on {
        if let Some(f) = s.own.iter().find(|m| m.id == *p).map(|m| m.file.clone()).or(c.file_of(p)) { let _ = place(&inst.join("mods").join(f), true); }
    }
    Ok(new.into_iter().filter(|m| m.dep).map(|m| m.title).collect())
}

/// Removes a mod and the needed mods that came with it, unless another mod still needs them.
#[tauri::command]
pub fn mod_remove(profile: String, id: String) -> Result<(), String> {
    let inst = ctx(&profile)?.inst;
    let _guard = STATE.lock().unwrap();
    let mut s = load(&inst);
    let mut next = Some(id);
    while let Some(id) = next.take() {
        let Some(i) = s.own.iter().position(|m| m.id == id) else { break };
        if !file_ok(&s.own[i].file) { return Err("Unknown mod.".into()); }
        let jar = inst.join("mods").join(&s.own[i].file);
        for f in [disabled(&jar), jar] {
            if f.exists() { std::fs::remove_file(&f).map_err(|_| "Close Minecraft first.".to_string())?; }
        }
        s.own.remove(i);
        s.off.retain(|o| *o != id);
        save(&inst, &s)?;
        next = s.own.iter().find(|m| m.dep && !s.own.iter().any(|o| o.needs.contains(&m.id))).map(|m| m.id.clone());
    }
    Ok(())
}
