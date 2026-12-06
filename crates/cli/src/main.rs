//! Developer CLI for the non-UI parts of the app.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Result, bail};
use stemsep_separator::Demucs;

fn read_f32(path: &Path) -> Result<Vec<f32>> {
    let bytes = std::fs::read(path)?;
    Ok(bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
}

/// Compares the Rust pipeline on one segment with the PyTorch reference written by
/// `tools/export/export.py --reference`.
fn parity(models_dir: &Path, name: &str) -> Result<()> {
    let mut demucs = Demucs::load(models_dir, name)?;
    let mix = read_f32(&models_dir.join(format!("reference/{name}_mix.f32")))?;
    let reference = read_f32(&models_dir.join(format!("reference/{name}_out.f32")))?;
    let t = Instant::now();
    let out = demucs.run_segment(&mix)?;
    let elapsed = t.elapsed();
    let seg = demucs.manifest.segment_samples;
    let mut max_err = 0f32;
    let mut max_ref = 0f32;
    for (s, o) in out.iter().enumerate() {
        let r = &reference[s * 2 * seg..(s + 1) * 2 * seg];
        for (a, b) in o.iter().zip(r) {
            max_err = max_err.max((a - b).abs());
            max_ref = max_ref.max(b.abs());
        }
    }
    println!(
        "parity: max abs err {max_err:.2e} (reference peak {max_ref:.3}); one {:.1}s segment took {:.2}s",
        seg as f64 / demucs.manifest.sample_rate as f64,
        elapsed.as_secs_f64()
    );
    if max_err > 2e-3 {
        bail!("parity check failed");
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let strs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    match strs.as_slice() {
        ["parity", models_dir, name] => parity(&PathBuf::from(models_dir), name),
        _ => {
            eprintln!("usage:\n  stemsep-cli parity <models_dir> <model>");
            Ok(())
        }
    }
}
