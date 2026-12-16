# Agent rules (QuickSTT repo)

## 1. The Windows dev host is the USER'S WORKING MACHINE.
- **Launching the new app on Windows is allowed** (the user approved it);
  **never test or verify behavior there** — no clicks, no hovers, no drag,
  no screenshots, no xdotool. Process/launch sanity (exists, version)
  only, then stop touching it.
- **All verification happens on the Mint box via SSH**: `hs01@192.168.1.12`,
  key `~/.ssh/hs01_windows_key`, deploy to `~/quickstt` from the verified
  GitHub release tarball. Vision/state verification via `xwininfo`/`xdotool`
  geometry + app logs only (no xdotool click/hover UI tests) — the user
  does interactive testing.

## 2. Release pipeline (autonomous, no questions).
- Bump `2.0.0-alpha.N` in `quickstt-rust/Cargo.toml`, `Cargo.lock`,
  `quickstt-rust/installer/quickstt.iss`, `CHANGELOG.md`; commit, tag
  `desktop-v2.0.0-alpha.N`, push. Never leave a release half-fixed:
  force-move the tag if a commit lands after tagging before publish.
- Build installer locally with `Build-Installer.ps1 -NoBuild`, upload it,
  regenerate `SHA256SUMS` including the installer, update release notes,
  verify hashes, redeploy Mint from the release tarball.
- Linux aarch64 tarball is built on the ARM64 Simplex VM
  (`ubuntu@129.151.239.19`, key
  `~/Downloads/ssh-key-2026-06-09 (1).key`, rustup stable in
  `~/.cargo/bin` — apt rustc is too old), NOT on GitHub (since alpha.83;
  the GitHub ARM runner upload hung 80 min on alpha.82). Build from the
  tagged tree, scp the tarball down, upload it, then regenerate
  `SHA256SUMS` including it. GitHub still builds Windows ARM64 portable,
  Windows x86_64, and Linux x86_64.
- GPU libraries (ggml-vulkan, DirectML) are NOT in any default payload
  (since alpha.84) — the app fetches the version-matched
  `quickstt-desktop-v<ver>-gpu-win64.zip` / `-gpu-linux-x86_64.zip` on
  demand when a GPU is detected. The Linux pack is built by CI (QVAC
  Vulkan .so staged separately); the Windows pack is zipped locally from
  repo `tools\nemotron\ggml-vulkan.dll` +
  `tools\parakeet\DirectML.dll` (layout `nemotron/…`, `parakeet/…`) and
  uploaded with the setup exe, then included in `SHA256SUMS`.
