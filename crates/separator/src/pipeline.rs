//! The whole separation job for one track: model → decode → separate → write stems → store.

use anyhow::{Context, Result, anyhow, bail};
use stem_audio::{decode, encode, resample};
use stem_core::jobs::JobHandle;
use stem_core::store::Separation;
use stem_core::{Settings, Store};

use crate::demucs::{Demucs, Device};
use crate::download::download_model;
use crate::models::ModelManifest;

/// Makes sure `model` is installed, downloading it if a download location is configured.
#[profiling::function]
pub fn ensure_model(settings: &Settings, model: &str, job: &JobHandle) -> Result<()> {
    let dir = settings.models_dir();
    if ModelManifest::is_installed(&dir, model) {
        return Ok(());
    }
    match settings
        .separation
        .models_base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(url) if crate::models::is_url(url) => {
            download_model(&dir, url, model, job).map(|_| ())
        }
        Some(folder) => {
            job.set_message(format!("Installing {model}"));
            crate::models::install_from_dir(std::path::Path::new(folder), &dir, model)
        }
        None => Err(anyhow!(
            "model '{model}' is not installed and no model source is configured"
        )),
    }
}

#[profiling::function]
pub fn separate_track(
    store: &Store,
    settings: &Settings,
    track_id: i64,
    model: &str,
    job: &JobHandle,
) -> Result<Separation> {
    let track = store
        .track(track_id)?
        .ok_or_else(|| anyhow!("track not found"))?;
    ensure_model(settings, model, job)?;

    job.set_total(0);
    job.set_message("Loading model");
    let mut demucs = Demucs::load(
        &settings.models_dir(),
        model,
        Device::from_setting(&settings.separation.device),
    )?;

    job.set_message("Decoding audio");
    let audio = decode::decode_file(&track.path)
        .with_context(|| format!("decoding {}", track.path.display()))?;
    let audio = resample::resample(audio.into_stereo(), demucs.manifest.sample_rate);
    if job.is_cancelled() {
        bail!("cancelled");
    }

    job.set_message(format!("Separating on the {}", demucs.device().label()));
    job.set_fraction(0.0);
    let stems = demucs.separate(&audio, |f| {
        job.set_fraction(f * 0.97);
        !job.is_cancelled()
    })?;

    job.set_message("Writing stems");
    // Makes the song's folder if it has none; from here on the folder has to stay.
    let final_dir = store.separation_dir(track_id, model)?;
    let tmp_dir = final_dir.with_extension("tmp");
    if tmp_dir.exists() {
        std::fs::remove_dir_all(&tmp_dir)?;
    }
    std::fs::create_dir_all(&tmp_dir)?;
    let format = encode::StemFormat::from_setting(&settings.separation.stem_format);
    // The stems are written next to where they go and moved there in one step at the end,
    // so a run that fails or is cancelled leaves the song as it was.
    let write = || -> Result<Vec<(String, std::path::PathBuf)>> {
        let mut rows = Vec::new();
        for (name, stem) in demucs.sources().iter().zip(&stems) {
            job.check_cancelled()?;
            let file = format!("{name}.{}", format.id());
            let path = tmp_dir.join(&file);
            encode::write_stem(&path, stem, format, settings.separation.stem_kbps)?;
            // Lets the waveform appear at once when the song is opened; optional.
            stem_audio::loader::cache_peaks(&path, stem).ok();
            rows.push((name.clone(), final_dir.join(file)));
        }
        job.check_cancelled()?;
        Ok(rows)
    };
    let rows = match write() {
        Ok(rows) => rows,
        Err(e) => {
            std::fs::remove_dir_all(&tmp_dir).ok();
            return Err(e);
        }
    };
    if final_dir.exists() {
        std::fs::remove_dir_all(&final_dir)?;
    }
    std::fs::rename(&tmp_dir, &final_dir)?;
    store.save_separation(track_id, model, &rows)?;
    job.set_fraction(1.0);
    job.set_message("Done");
    store
        .separation_for_track(track_id)?
        .ok_or_else(|| anyhow!("separation was not saved"))
}
