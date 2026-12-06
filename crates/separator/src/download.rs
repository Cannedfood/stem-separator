//! Resumable, checksum-verified model downloads.

use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use stemsep_core::jobs::JobHandle;

use crate::models::{ModelManifest, sha256_file};

fn client() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .user_agent("stem-separator")
        .connect_timeout(std::time::Duration::from_secs(20))
        .timeout(None)
        .build()?)
}

/// Downloads `<base_url>/<name>.json` and the files it lists into `models_dir`.
/// Partial downloads are kept as `*.part` and resumed with HTTP range requests.
pub fn download_model(
    models_dir: &Path,
    base_url: &str,
    name: &str,
    job: &JobHandle,
) -> Result<ModelManifest> {
    std::fs::create_dir_all(models_dir)?;
    let base = base_url.trim_end_matches('/');
    let client = client()?;

    job.set_message(format!("Fetching {name} manifest"));
    let text = client
        .get(format!("{base}/{name}.json"))
        .send()
        .and_then(|r| r.error_for_status())
        .with_context(|| format!("downloading manifest for {name}"))?
        .text()?;
    let manifest: ModelManifest = serde_json::from_str(&text).context("parsing model manifest")?;

    job.set_total(manifest.total_size());
    let mut done_before = 0u64;
    for f in &manifest.files {
        if f.file.contains('/') || f.file.contains("..") {
            bail!("invalid file name in manifest");
        }
        let dest = models_dir.join(&f.file);
        let part = models_dir.join(format!("{}.part", f.file));
        let complete = std::fs::metadata(&dest)
            .map(|m| m.len() == f.size)
            .unwrap_or(false);
        if !complete {
            let mut have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            if have > f.size {
                std::fs::remove_file(&part).ok();
                have = 0;
            }
            if have < f.size {
                job.set_message(format!("Downloading {}", f.file));
                let mut req = client.get(format!("{base}/{}", f.file));
                if have > 0 {
                    req = req.header("Range", format!("bytes={have}-"));
                }
                let mut resp = req
                    .send()
                    .and_then(|r| r.error_for_status())
                    .with_context(|| format!("downloading {}", f.file))?;
                if have > 0 && resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
                    have = 0; // server ignored the range: start over
                }
                let mut out = std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(have == 0)
                    .append(have > 0)
                    .open(&part)?;
                let mut buf = vec![0u8; 1 << 16];
                job.set_done(done_before + have);
                loop {
                    if job.is_cancelled() {
                        bail!("cancelled");
                    }
                    let n = resp
                        .read(&mut buf)
                        .with_context(|| format!("downloading {}", f.file))?;
                    if n == 0 {
                        break;
                    }
                    out.write_all(&buf[..n])?;
                    job.inc(n as u64);
                }
                out.flush()?;
            }
            job.set_message(format!("Verifying {}", f.file));
            let got = sha256_file(&part)?;
            if got != f.sha256 {
                std::fs::remove_file(&part).ok();
                return Err(anyhow!(
                    "checksum mismatch for {} (download removed, try again)",
                    f.file
                ));
            }
            std::fs::rename(&part, &dest)?;
        }
        done_before += f.size;
        job.set_done(done_before);
    }
    std::fs::write(models_dir.join(format!("{name}.json")), text)?;
    Ok(manifest)
}
