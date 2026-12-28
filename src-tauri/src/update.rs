//! Tells the page when a newer launcher is on GitHub. It only looks: nothing is downloaded or installed by itself.

use crate::game::download;
use serde_json::Value;

const LATEST: &str = "https://api.github.com/repos/davidistcoollol/pulseclient-launcher/releases/latest";
const PAGE: &str = "https://github.com/davidistcoollol/pulseclient-launcher/releases/latest";

/// "v1.2.3" or "1.2.3" -> (1, 2, 3). Anything else is not a version we understand.
fn parse(v: &str) -> Option<(u32, u32, u32)> {
    let mut n = v.trim().trim_start_matches('v').split('.').map(|x| x.parse().ok());
    let r = (n.next()??, n.next()??, n.next()??);
    n.next().is_none().then_some(r)
}

fn newer(latest: &str, current: &str) -> bool {
    matches!((parse(latest), parse(current)), (Some(l), Some(c)) if l > c)
}

/// The newest version number if it is newer than this launcher. Problems (no internet, no release yet) are not worth a message.
#[tauri::command]
pub async fn update_check() -> Option<String> {
    let res = download::client().get(LATEST).header("Accept", "application/vnd.github+json").send().await.ok()?;
    if !res.status().is_success() {
        return None;
    }
    let v: Value = serde_json::from_slice(&res.bytes().await.ok()?).ok()?;
    let tag = v["tag_name"].as_str()?;
    newer(tag, env!("CARGO_PKG_VERSION")).then(|| tag.trim_start_matches('v').to_string())
}

/// Opens the download page in the browser. The address is fixed, the page cannot choose another one.
#[tauri::command]
pub fn update_open() -> Result<(), String> {
    crate::auth::open_browser(PAGE).map_err(|f| f.msg)
}

#[cfg(test)]
mod tests {
    use super::newer;

    #[test]
    fn compares_versions() {
        assert!(newer("v0.1.1", "0.1.0"));
        assert!(newer("0.10.0", "0.9.9"));
        assert!(newer("v1.0.0", "0.99.99"));
        assert!(!newer("v0.1.0", "0.1.0"));
        assert!(!newer("v0.1.0", "0.2.0"));
        assert!(!newer("nightly", "0.1.0"));
        assert!(!newer("v0.2", "0.1.0"));
    }
}
