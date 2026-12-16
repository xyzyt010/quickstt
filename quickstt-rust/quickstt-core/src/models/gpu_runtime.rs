//! On-demand GPU runtime pack.
//!
//! The Vulkan (ggml) and DirectML libraries are NOT shipped in the
//! default install: they are only needed to run local speech engines on
//! a GPU, and CPU-only machines would carry ~60 MB for nothing. When a
//! GPU with a Vulkan loader (any modern driver, iGPUs included) or a
//! discrete adapter is detected, the version-matched pack for this
//! OS/arch is fetched from the GitHub release and extracted beside the
//! engines that load it (`tools/nemotron`, `tools/parakeet`,
//! `tools/qvac_parakeet`). Engines fall back to CPU automatically when
//! the libraries are absent.

use std::path::{Path, PathBuf};

/// Release asset name of the GPU pack for this platform, if one is
/// published for it. Windows ARM64 / Linux aarch64 have no pack yet
/// (their engines are CPU builds — nothing to fetch).
pub fn pack_asset_name() -> Option<String> {
    let ver = env!("CARGO_PKG_VERSION");
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some(format!("quickstt-desktop-v{ver}-gpu-win64.zip"))
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some(format!("quickstt-desktop-v{ver}-gpu-linux-x86_64.zip"))
    } else {
        None
    }
}

/// Download URL of the pack on the matching GitHub release.
pub fn pack_url() -> Option<String> {
    pack_asset_name().map(|a| {
        format!(
            "https://github.com/xyzyt010/quickstt/releases/download/desktop-v{}/{a}",
            env!("CARGO_PKG_VERSION")
        )
    })
}

/// True when this machine plausibly benefits from the GPU pack: a
/// Vulkan loader is installed (every modern GPU driver ships one,
/// integrated GPUs included) or a discrete GPU was detected.
pub fn gpu_detected() -> bool {
    #[cfg(windows)]
    {
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
        let loader = Path::new(&windir)
            .join("System32")
            .join("vulkan-1.dll")
            .exists();
        loader || crate::engine::HardwareInfo::detect().has_discrete_gpu
    }
    #[cfg(target_os = "linux")]
    {
        let icd = std::fs::read_dir("/usr/share/vulkan/icd.d")
            .map(|mut it| it.any(|e| e.is_ok()))
            .unwrap_or(false);
        icd || crate::engine::HardwareInfo::detect().has_discrete_gpu
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        false
    }
}

/// Candidate tools roots in engine-detect priority order (mirrors
/// `models::engine::SttEngineConfig::detect`): deb/AppImage layout
/// (`<prefix>/lib/quickstt/tools` relative to the exe in `<prefix>/bin`),
/// portable/setup layout (`tools/` beside the exe), the absolute deb
/// path, then dev ancestors (repo-root `tools/`).
fn tools_root_candidates(exe_dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![
        exe_dir.join("../lib/quickstt/tools"),
        exe_dir.join("tools"),
        PathBuf::from("/usr/lib/quickstt/tools"),
    ];
    for anc in exe_dir.ancestors() {
        out.push(anc.join("tools"));
    }
    out
}

fn has_engine_dirs(p: &Path) -> bool {
    p.join("parakeet").is_dir()
        || p.join("nemotron").is_dir()
        || p.join("qvac_parakeet").is_dir()
}

/// The `tools/` root that sits beside the engines (first candidate
/// that actually contains engine dirs).
pub fn tools_root() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    tools_root_candidates(dir).into_iter().find(|c| has_engine_dirs(c))
}

/// Engine dir under the tools root (`nemotron`, `parakeet`, ...).
pub fn engine_dir(name: &str) -> Option<PathBuf> {
    tools_root().map(|r| r.join(name))
}

/// User-writable mirror of the tools layout under the models root.
/// Deb installs keep engines in root-owned `/usr/lib/quickstt/tools`,
/// where a normal user cannot extract the pack — it lands here
/// instead, and the QVAC loader path includes it (see engine.rs).
pub fn runtimes_root() -> PathBuf {
    crate::models::catalog::models_root().join("runtimes/gpu-tools")
}

pub fn runtimes_engine_dir(name: &str) -> PathBuf {
    runtimes_root().join(name)
}

fn dir_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".gpu-pack-write-test");
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Where pack extraction goes: the real tools root when writable
/// (setup/portable installs), else the runtimes mirror.
pub fn extract_root() -> Option<PathBuf> {
    if let Some(root) = tools_root() {
        if dir_writable(&root) {
            return Some(root);
        }
    }
    let rt = runtimes_root();
    if dir_writable(&rt) {
        Some(rt)
    } else {
        None
    }
}

fn lib_present(engine: &str, lib: &str) -> bool {
    engine_dir(engine)
        .map(|d| d.join(lib).exists())
        .unwrap_or(false)
        || runtimes_engine_dir(engine).join(lib).exists()
}

/// True when every library of the pack is in place (beside its engine
/// or in the runtimes mirror).
pub fn pack_installed() -> bool {
    #[cfg(windows)]
    {
        lib_present("nemotron", "ggml-vulkan.dll")
            && lib_present("parakeet", "DirectML.dll")
    }
    #[cfg(target_os = "linux")]
    {
        lib_present("qvac_parakeet", "libggml-vulkan.so")
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        false
    }
}

/// True when the ggml Vulkan backend library sits beside `exe` (ggml
/// loads it from the executable's own directory) or in the runtimes
/// mirror. Without it, `--backend vulkan` fails hard, so callers
/// downgrade to CPU.
pub fn vulkan_lib_present(exe: &Path) -> bool {
    let name = if cfg!(windows) {
        "ggml-vulkan.dll"
    } else {
        "libggml-vulkan.so"
    };
    if exe
        .parent()
        .map(|d| d.join(name).exists())
        .unwrap_or(false)
    {
        return true;
    }
    ["nemotron", "qvac_parakeet"]
        .iter()
        .any(|e| runtimes_engine_dir(e).join(name).exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deb_layout_candidate_ranks_first() {
        // deb: exe /usr/bin/quickstt → ../lib/quickstt/tools wins.
        let cands = tools_root_candidates(Path::new("/usr/bin"));
        assert_eq!(cands[0], PathBuf::from("/usr/bin/../lib/quickstt/tools"));
        assert!(cands.contains(&PathBuf::from("/usr/lib/quickstt/tools")));
    }

    #[test]
    fn portable_layout_candidate_present() {
        let cands = tools_root_candidates(Path::new("/home/user/quickstt"));
        assert!(cands.contains(&PathBuf::from("/home/user/quickstt/tools")));
    }
}
