//! Shared HTTP download helper for model / TTS / assistant assets.
//!
//! One implementation for every platform: streamed to `<dest>.part` with
//! byte-accurate progress, then atomically renamed into place.
//!
//! Why this module exists: the previous per-module copies used
//! `dest.with_extension("part")` to build the temporary name. For a
//! destination that ALREADY ended in `.part` (the Cactus wheel
//! `cactus_runtime.whl.part`, the ONNX Runtime `ort.zip.part`) that returns
//! the SAME path, so the code deleted the freshly downloaded file and then
//! failed to rename it. The result: the big TTS weights landed on Linux
//! Mint, but `libcactus.so` / `libonnxruntime.so` never did and both
//! features stayed "not installed". Appending `.part` unconditionally (and
//! refusing the rename when part == dest) makes that impossible.

use anyhow::{Context, Result};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// One HTTP agent for every asset download: 30 s connect timeout, 120 s
/// read timeout, NO whole-file cap — a slow but healthy link must still be
/// able to finish a 120 MB model.
fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(std::time::Duration::from_secs(30))
            .timeout_read(std::time::Duration::from_secs(120))
            .user_agent("QuickSTT/2.0 (+https://github.com/xyzyt010/quickstt)")
            .build()
    })
}

/// `dest` + ".part" — never equal to `dest`, even when `dest` already ends
/// in ".part" (see the module docs). Public so callers can clean up a stale
/// partial file on retry.
pub fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_os_string();
    s.push(".part");
    PathBuf::from(s)
}

/// Stream `url` into `dest` (via `dest.part`), calling `on_progress(received,
/// total)` at most ~20x/second. `total` is 0 when the server sends no
/// Content-Length. Verified with redirects (Hugging Face → CDN) and range
/// servers; `timeout` is per-connect/per-read, NOT a whole-file cap, so a
/// slow but healthy link can still finish a 120 MB model.
pub fn fetch_to_file<F>(url: &str, dest: &Path, mut on_progress: F) -> Result<()>
where
    F: FnMut(u64, u64),
{
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create {}", parent.display()))?;
    }
    let resp = agent()
        .get(url)
        .call()
        .with_context(|| format!("GET {url} failed"))?;
    let status = resp.status();
    if !(200..300).contains(&status) {
        anyhow::bail!("GET {url} returned HTTP {status}");
    }
    let total = resp
        .header("Content-Length")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0);

    let part = part_path(dest);
    let mut reader = resp.into_reader();
    let mut out = std::fs::File::create(&part)
        .with_context(|| format!("create {}", part.display()))?;
    let mut buf = vec![0u8; 128 * 1024];
    let mut received: u64 = 0;
    let mut last_report = std::time::Instant::now();
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        received += n as u64;
        if last_report.elapsed().as_millis() >= 50 {
            last_report = std::time::Instant::now();
            on_progress(received, total);
        }
    }
    out.flush()?;
    drop(out);
    on_progress(received, total.max(received));

    // Defensive: part_path always appends, so this can only trigger if a
    // future caller changes the scheme — never delete the finished bytes.
    if part == dest {
        return Ok(());
    }
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    std::fs::rename(&part, dest).with_context(|| {
        format!("rename {} -> {}", part.display(), dest.display())
    })?;
    Ok(())
}

/// Extract the first archive member whose *file name* matches into `dest`.
/// Returns the extracted size (0 = nothing matched).
pub fn extract_from_zip<F>(zip_path: &Path, dest: &Path, mut pick: F) -> Result<u64>
where
    F: FnMut(&str, u64) -> bool,
{
    let f = std::fs::File::open(zip_path)
        .with_context(|| format!("open {}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(f)
        .with_context(|| format!("read zip {}", zip_path.display()))?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name().to_string();
        if !pick(&name, entry.size()) {
            continue;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(dest)?;
        std::io::copy(&mut entry, &mut out)?;
        out.flush()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(m) = std::fs::metadata(dest) {
                let mut p = m.permissions();
                p.set_mode(p.mode() | 0o755);
                let _ = std::fs::set_permissions(dest, p);
            }
        }
        return Ok(entry.size());
    }
    Ok(0)
}

/// Extract the first `.tar.bz2` member whose file name matches into `dest`.
pub fn extract_from_tar_bz2<F>(archive_path: &Path, dest: &Path, mut pick: F) -> Result<u64>
where
    F: FnMut(&str, u64) -> bool,
{
    let f = std::fs::File::open(archive_path)
        .with_context(|| format!("open {}", archive_path.display()))?;
    let dec = bzip2::read::BzDecoder::new(f);
    let mut tar = tar::Archive::new(dec);
    for entry in tar.entries()? {
        let mut e = entry?;
        let name = e.path()?.to_string_lossy().to_string();
        let size = e.size();
        if !pick(&name, size) {
            continue;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(dest)?;
        std::io::copy(&mut e, &mut out)?;
        out.flush()?;
        return Ok(size);
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_zip_and_tarbz2_payloads() {
        let dir = std::env::temp_dir().join(format!(
            "quickstt-fetch-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // ONNX Runtime Linux archive shape: lib/libonnxruntime.so.N
        let zp = dir.join("ort.zip");
        {
            let f = std::fs::File::create(&zp).unwrap();
            let mut w = zip::ZipWriter::new(f);
            w.start_file(
                "onnxruntime-linux-x64/lib/libonnxruntime.so.1.23.2",
                zip::write::FileOptions::default(),
            )
            .unwrap();
            w.write_all(&vec![7u8; 4096]).unwrap();
            w.finish().unwrap();
        }
        let out = dir.join("libonnxruntime.so");
        let n = extract_from_zip(&zp, &out, |name, size| {
            name.ends_with("libonnxruntime.so.1.23.2") && size > 1024
        })
        .unwrap();
        assert_eq!(n, 4096);
        assert_eq!(std::fs::read(&out).unwrap().len(), 4096);

        // Windows archive shape: onnxruntime.dll
        let tp = dir.join("ort.tar.bz2");
        {
            let f = std::fs::File::create(&tp).unwrap();
            let enc = bzip2::write::BzEncoder::new(f, bzip2::Compression::fast());
            let mut b = tar::Builder::new(enc);
            let data = vec![9u8; 8192];
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, "onnxruntime-win-x64/lib/onnxruntime.dll", &data[..])
                .unwrap();
            b.into_inner().unwrap().finish().unwrap();
        }
        let out2 = dir.join("onnxruntime.dll");
        let n2 = extract_from_tar_bz2(&tp, &out2, |name, size| {
            name.ends_with("onnxruntime.dll") && size > 1024
        })
        .unwrap();
        assert_eq!(n2, 8192);
        assert_eq!(std::fs::read(&out2).unwrap().len(), 8192);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn part_path_never_equals_dest() {
        // The exact shapes that used to break: ".part" destinations.
        for dest in [
            "cactus_runtime.whl.part",
            "ort.zip.part",
            "eve.safetensors",
            "a.b.c.part",
        ] {
            let d = PathBuf::from(dest);
            let p = part_path(&d);
            assert_ne!(p, d, "part path collided for {dest}");
            assert!(p.to_string_lossy().ends_with(".part"));
        }
    }
}