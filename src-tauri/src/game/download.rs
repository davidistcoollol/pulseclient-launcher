//! Downloads with SHA-1 check, retries and a small number of parallel connections.

use futures_util::{stream, StreamExt};
use reqwest::Client;
use sha1::{Digest, Sha1};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

/// Parallel downloads. Kept low so a weak laptop and a slow connection stay usable.
const PARALLEL: usize = 12;

pub struct Job {
    pub url: String,
    pub dest: PathBuf,
    pub sha1: Option<String>,
    pub size: Option<u64>,
}

pub fn client() -> Client {
    Client::builder()
        .user_agent(concat!("PulseClientLauncher/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(120))
        .build()
        .expect("http client")
}

pub fn sha1_hex(data: &[u8]) -> String {
    let mut h = Sha1::new();
    h.update(data);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// True if the file is missing or does not match. Uses the size when known (fast);
/// hashes the file only when there is no size to compare.
fn needed(job: &Job) -> bool {
    let Ok(meta) = std::fs::metadata(&job.dest) else { return true };
    if let Some(size) = job.size {
        return meta.len() != size;
    }
    if let Some(want) = &job.sha1 {
        return std::fs::read(&job.dest).map(|d| &sha1_hex(&d) != want).unwrap_or(true);
    }
    false
}

/// Writes through a temp file so a cancelled download never leaves half a file behind.
pub fn write_atomic(dest: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = dest.with_extension("part");
    std::fs::write(&tmp, data).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, dest).map_err(|e| format!("{}: {e}", dest.display()))
}

async fn fetch(client: &Client, job: &Job) -> Result<(), String> {
    let mut last = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(600 * attempt)).await;
        }
        let res = async {
            let bytes = client.get(&job.url).send().await?.error_for_status()?.bytes().await?;
            Ok::<_, reqwest::Error>(bytes)
        }
        .await;
        match res {
            Ok(bytes) => {
                if let Some(want) = &job.sha1 {
                    let got = sha1_hex(&bytes);
                    if &got != want {
                        last = format!("{}: file is damaged (checksum does not match)", job.url);
                        continue;
                    }
                }
                return write_atomic(&job.dest, &bytes);
            }
            Err(e) => last = format!("{}: {e}", job.url),
        }
    }
    Err(last)
}

/// Downloads every job that is missing or broken. Calls `progress(done, total)` now and then.
/// Returns how many files were downloaded.
pub async fn run(
    client: &Client,
    jobs: Vec<Job>,
    cancel: &AtomicBool,
    progress: impl Fn(usize, usize) + Sync,
) -> Result<usize, String> {
    // the asset lists name some files twice; two downloads of one file would get in each other's way
    let mut seen = std::collections::HashSet::new();
    let todo: Vec<Job> = jobs.into_iter().filter(|j| seen.insert(j.dest.clone())).filter(needed).collect();
    let total = todo.len();
    if total == 0 {
        return Ok(0);
    }
    let done = AtomicUsize::new(0);
    let (done, progress) = (&done, &progress);
    let results: Vec<Result<(), String>> = stream::iter(todo.into_iter())
        .map(|job: Job| async move {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".to_string());
            }
            let r = fetch(client, &job).await;
            let n = done.fetch_add(1, Ordering::Relaxed) + 1;
            if n == total || n % 25 == 0 {
                progress(n, total);
            }
            r
        })
        .buffer_unordered(PARALLEL)
        .collect()
        .await;
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    if let Some(Err(e)) = results.into_iter().find(|r| r.is_err()) {
        return Err(e);
    }
    Ok(total)
}

/// Fetches JSON and keeps a copy on disk. When offline the saved copy is used instead.
pub async fn json_cached(client: &Client, url: &str, cache: &Path) -> Result<(serde_json::Value, bool), String> {
    let online = async {
        let text = client.get(url).send().await?.error_for_status()?.text().await?;
        Ok::<_, reqwest::Error>(text)
    }
    .await;
    match online {
        Ok(text) => {
            let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{url}: {e}"))?;
            write_atomic(cache, text.as_bytes())?;
            Ok((v, true))
        }
        Err(e) => {
            let text = std::fs::read_to_string(cache).map_err(|_| format!("No internet and no saved copy: {e}"))?;
            let v = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", cache.display()))?;
            Ok((v, false))
        }
    }
}
