#!/usr/bin/env bash
# Build the release APK on Linux (the counterpart of build-apk.ps1 and the
# packaging step of .github/workflows/release.yml):
#
#   1. cargo apk build -> Rust library (libquickstt_android.so) + skeleton APK
#   2. javac + d8      -> classes.dex with every helper (keyboard, panels, bubble)
#   3. aapt2           -> our manifest + resources (IME, services, icons)
#   4. merge + align + apksigner
#
# Requirements:
#   * Rust with the aarch64-linux-android target + cargo-apk 0.10.0
#   * Android SDK with platform + build-tools (34+; 35+ for JDK 21)
#   * Android NDK r27 (for the AAudio shim)
#   * JDK 17+ (keytool, jarsigner, apksigner)
#
# Usage: ./build-apk.sh            (release build; ANDROID_HOME required)
#        QS_KEYSTORE=/path/to.jks ./build-apk.sh
#
# When no keystore is found at quickstt-release.jks (or $QS_KEYSTORE), a
# throwaway key is generated in target/ so the APK is installable for local
# testing; the published APK has to be signed with the release key.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT"

# ── SDK / tool lookup ────────────────────────────────────────────────────────
SDK=""
for candidate in "${ANDROID_HOME:-}" "${ANDROID_SDK_ROOT:-}" "$ROOT/../.android-sdk" "$HOME/Android/Sdk" /opt/android-sdk; do
  if [ -n "$candidate" ] && [ -d "$candidate/build-tools" ] && [ -d "$candidate/platforms" ]; then
    SDK="$candidate"
    break
  fi
done
if [ -z "$SDK" ]; then
  echo "error: Android SDK not found (set ANDROID_HOME)" >&2
  exit 1
fi
export ANDROID_HOME="$SDK" ANDROID_SDK_ROOT="$SDK"
BUILD_TOOLS="$(ls -d "$SDK"/build-tools/*/ | sort -V | tail -1)"
PLATFORM="$(ls -d "$SDK"/platforms/android-* | sort -V | tail -1)"
ANDROID_JAR="$PLATFORM/android.jar"

NDK="${ANDROID_NDK_ROOT:-${ANDROID_NDK_HOME:-}}"
if [ -z "$NDK" ]; then
  NDK="$(ls -d "$SDK"/ndk/*/ 2>/dev/null | sort -V | tail -1 || true)"
fi
if [ -n "$NDK" ]; then
  export ANDROID_NDK_ROOT="${NDK%/}" ANDROID_NDK="${NDK%/}"
  NDK_BIN="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
  [ -d "$NDK_BIN" ] && export PATH="$NDK_BIN:$PATH"
fi
export ANDROID_BUILD_TOOLS_VERSION="$(basename "${BUILD_TOOLS%/}")"
export ANDROID_PLATFORM="$(basename "$PLATFORM")"

WORK="$ROOT/target/dex-linux"
rm -rf "$WORK"
mkdir -p "$WORK/classes" "$WORK/dex" "$WORK/manifest"

# cargo-apk wants quickstt-release.jks (path configured in Cargo.toml).
KEYSTORE="${QS_KEYSTORE:-$ROOT/quickstt-release.jks}"
if [ ! -f "$KEYSTORE" ]; then
  echo "==> no keystore found — generating a throwaway key for local testing"
  KEYSTORE="$WORK/quickstt-test.jks"
  keytool -genkeypair -keystore "$KEYSTORE" -storepass quickstt -keypass quickstt \
    -alias quickstt -keyalg RSA -keysize 2048 -validity 10000 \
    -dname "CN=QuickSTT Local Build, O=QuickSTT, C=US" >/dev/null 2>&1
  ln -sf "$KEYSTORE" "$ROOT/quickstt-release.jks"
  trap 'rm -f "$ROOT/quickstt-release.jks"' EXIT
fi

echo "==> building the Rust library (cargo apk)"
cargo apk build --release --target aarch64-linux-android --lib
SRC_APK="target/release/apk/quickstt-android.apk"
if [ ! -f "$SRC_APK" ]; then
  echo "error: cargo apk did not produce $SRC_APK" >&2
  exit 1
fi

echo "==> compiling the Java helpers"
javac --release 8 -nowarn -classpath "$ANDROID_JAR" -d "$WORK/classes" java/ai/quickstt/app/*.java
"$BUILD_TOOLS/d8" --min-api 26 --output "$WORK/dex" "$WORK"/classes/ai/quickstt/app/*.class

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
MAJOR="${VERSION%%.*}"; REST="${VERSION#*.}"
MINOR="${REST%%.*}"; PATCH="${REST#*.}"
VERSION_CODE=$((0x1000000 + MINOR * 256 + PATCH))

echo "==> compiling the manifest + resources"
# Public builds are the Core variant: the optional accessibility companion
# service is stripped so Play Protect's enhanced sideload protection does not
# block the APK (it blocks BIND_ACCESSIBILITY_SERVICE declarations). Pass
# --full to keep the accessibility service for ADB/sideload companions.
MANIFEST="AndroidManifest.xml"
if [ "${1:-}" != "--full" ]; then
  python3 - "$MANIFEST" "$WORK/manifest/AndroidManifest-core.xml" <<'PY'
import re, sys
src = open(sys.argv[1], encoding="utf-8").read()
replacement = (
    "<!-- Keyboard Companion (accessibility service) intentionally omitted from the public APK:\n"
    "     Play Protect's enhanced fraud protection blocks internet-sideloaded APKs that declare\n"
    "     BIND_ACCESSIBILITY_SERVICE. The keyboard IME and all local STT features still ship. -->"
)
new, n = re.subn(r"<!-- Optional keyboard companion.*?</service>", replacement, src, flags=re.S)
if n != 1:
    raise SystemExit("CoreOnly: accessibility service block not found in AndroidManifest.xml")
open(sys.argv[2], "w", encoding="utf-8").write(new)
PY
  MANIFEST="$WORK/manifest/AndroidManifest-core.xml"
  echo "    core manifest: accessibility companion service stripped (use --full to keep it)"
fi
"$BUILD_TOOLS/aapt2" compile --dir res -o "$WORK/manifest/res.zip"
"$BUILD_TOOLS/aapt2" link -I "$ANDROID_JAR" \
  --manifest "$MANIFEST" -R "$WORK/manifest/res.zip" \
  --auto-add-overlay --min-sdk-version 26 --target-sdk-version 34 \
  --version-code "$VERSION_CODE" --version-name "$VERSION" \
  -o "$WORK/manifest/manifest.apk"

echo "==> merging the APK (dex, manifest, engines, bundled model)"
WORK="$WORK" SRC_APK="$SRC_APK" python3 - <<'PY'
import os, zipfile

work = os.environ["WORK"]
src = os.environ["SRC_APK"]
dst = os.path.join(work, "with-dex.apk")
engines = [
    ("libwhisper-cli.so", "prebuilt/whisper-cli-arm64-v8a"),
    ("libneedle.so", "prebuilt/needle-arm64-v8a"),
    ("libtranscribe-cli.so", "prebuilt/transcribe-cli-arm64-v8a"),
]

manifest_entries = {}
with zipfile.ZipFile(os.path.join(work, "manifest", "manifest.apk")) as zm:
    for item in zm.infolist():
        manifest_entries[item.filename] = (item.compress_type, zm.read(item.filename))

with zipfile.ZipFile(src) as zin, zipfile.ZipFile(dst, "w") as zout:
    stamp = None
    for item in zin.infolist():
        stamp = item.date_time
        if item.filename in manifest_entries:
            continue
        info = zipfile.ZipInfo(item.filename, date_time=item.date_time)
        info.compress_type = item.compress_type
        info.external_attr = item.external_attr
        info.create_system = item.create_system
        zout.writestr(info, zin.read(item.filename))
    for name, (_, data) in manifest_entries.items():
        info = zipfile.ZipInfo(name, date_time=stamp)
        # targetSdk 30+ needs resources.arsc stored uncompressed.
        info.compress_type = zipfile.ZIP_STORED if name == "resources.arsc" else zipfile.ZIP_DEFLATED
        zout.writestr(info, data)
    zout.write(os.path.join(work, "dex", "classes.dex"), "classes.dex")
    # Bundled Cactus Whistle 16M: works offline on the first launch.
    bundled = "prebuilt/whistle.cact"
    if os.path.isfile(bundled):
        with open(bundled, "rb") as handle:
            data = handle.read()
        info = zipfile.ZipInfo("assets/models/whistle.cact", date_time=stamp)
        info.compress_type = zipfile.ZIP_DEFLATED
        zout.writestr(info, data)
    # The engines live in lib/ so the installer extracts them executable.
    for name, path in engines:
        with open(path, "rb") as handle:
            data = handle.read()
        info = zipfile.ZipInfo("lib/arm64-v8a/" + name, date_time=stamp)
        info.compress_type = zipfile.ZIP_DEFLATED
        info.external_attr = 0o755 << 16
        zout.writestr(info, data)
PY

echo "==> aligning and signing"
"$BUILD_TOOLS/zipalign" -f -p 4 "$WORK/with-dex.apk" "$WORK/aligned.apk"
"$BUILD_TOOLS/apksigner" sign --ks "$KEYSTORE" --ks-key-alias quickstt \
  --ks-pass pass:quickstt --key-pass pass:quickstt \
  --out "$WORK/quickstt-android.apk" "$WORK/aligned.apk"
"$BUILD_TOOLS/apksigner" verify "$WORK/quickstt-android.apk"

echo "==> built $WORK/quickstt-android.apk"
ls -lh "$WORK/quickstt-android.apk"
