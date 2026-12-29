# QuickSTT for Android

Touch-first port of QuickSTT. The dashboard is a **new** Slint scene
(`ui/android.slint`) designed for phones — bottom navigation, a one-glance
Listen screen, 48 DIP minimum targets — not a shrunken copy of the desktop
window.

**Releases of this app are Android-only**: `v2.0.0-alpha.25+` ship the APK and
`SHA256SUMS` and nothing else. Windows and Linux are not rebuilt or touched by
an Android release. The desktop app has its own release line: tags `desktop-v*`
build and publish the Linux `.deb`/`.tar.gz` (see `.github/workflows/release-desktop.yml`).

## Status

| Piece | State |
|---|---|
| Rust + Slint native Android app (`android_main`) | ✅ builds / installs |
| Touch-first dashboard (Listen, History, Models, Settings) | ✅ implemented |
| Desktop preview of the Android scene | ✅ `cargo run --example preview` |
| **Microphone capture** (NDK AAudio, 16 kHz mono) | ✅ implemented |
| **Input conditioning** (DC removal, soft limiting, clip/dead watch) | ✅ implemented |
| **Microphone self-test** ("Test mic" in the setup card) | ✅ implemented |
| **Runtime permission flow** (system dialog + result pickup) | ✅ implemented |
| **On-device transcription** (three engines for arm64-v8a) | ✅ implemented |
| **Clipboard copy** of the finished transcript | ✅ implemented |
| **Floating squircle pill over other apps** (`TYPE_APPLICATION_OVERLAY`) | ✅ implemented |
| **Interactive squircle pill** (translucent 48dp compact icon → grey borderless 248x54dp expanded bar, white live waveforms from the mic RMS history, sharp ✕ / ✓ buttons, round onload-offload spinner) | ✅ implemented (`Bubble.java`) |
| **Foreground service** (the bubble keeps working in other apps) | ✅ implemented (`SpeechService`) |
| **Battery optimisation exemption** (the app is not put to sleep) | ✅ implemented |
| **Model download in-app** (7 downloads + 1 bundled model, real byte progress) | ✅ implemented (Android HTTP stack) |
| **Bundled Cactus Whistle 16M** (works offline on first launch, no download) | ✅ implemented (`assets/models/whistle.cact`) |
| **Automatic onload on start & 30 s idle auto-offload** with round loading spinner | ✅ implemented (persistent `--worker` + pinned buffers) |
| **Model self-test** ("Test this model" — records 4 s, runs the engine) | ✅ implemented |
| **Full Gboard-style keyboard IME** (`QuickSttInputMethodService` + `KeyboardView`: QWERTY/AZERTY/QWERTZ/QWERTY-Ñ/Greek/Arabic/Devanagari + 15 languages, number row, long-press accents, glide typing, suggestions, one-handed mode, spacebar cursor scrub, backspace swipe-delete, emoji & clipboard panels, 3 themes, key previews/haptics) | ✅ implemented |
| **In-keyboard local STT** (voice panel with pulsing mic orb, live waveform, loading arcs, live partial typing via `setComposingText`, `commitText` on stop, Clean/Verbatim toggle, model switcher + downloader + language picker right inside the keyboard) | ✅ implemented |
| **Keyboard Playground** (`KeyboardPlaygroundActivity`: native EditText, live IME status, one-tap keyboard enable/picker) | ✅ implemented |
| **Cohere Transcribe 2.0 Nano (456M) & 2B** in the model catalog, downloadable in-app and from the keyboard, run through the bundled `transcribe-cli --worker` (persistent model, `--style clean\|verbatim`, 14 languages + auto-detect) | ✅ implemented |
| **Durable history** (versioned JSONL in filesDir, atomic saves, per-turn delete/clear incl. retained audio, history on/off setting, password fields never saved) | ✅ implemented (`src/store.rs`) |
| **Cloud API transcription** (Groq + OpenAI + Deepgram; AndroidKeyStore-encrypted keys, Java HTTPS, selectable only with a stored key) | ✅ implemented (`ApiClient.java`, `src/api.rs`) |
| **Persisted settings** (auto-offload + idle seconds, live mode, history, language, selected/API model — `settings.json`, atomic) | ✅ implemented |
| **Configurable idle auto-offload** (15–900 s picker; was hard-coded 30 s) | ✅ implemented |
| **Desktop monochrome theme** (black/#0E0E0E/#262626, white primary, no blue; `ChevronDropdown` pickers) | ✅ implemented |
| **5-page interactive onboarding** (dark grey, vector-drawn; mic / overlay / voice keyboard / bundled model) | ✅ implemented |
| **Share sheet** for the last transcript | ✅ implemented |
| **Activity log + status line (every action says what it did)** | ✅ implemented |
| **Tab bar with real icons and an active marker** | ✅ implemented |
| Always-on wake word (background mic) | ⏳ needs the foreground service to record |

## The engines are real

Three engines are cross-compiled for `arm64-v8a` with the Android NDK and
ship **inside the APK**, in the APK's `lib/arm64-v8a/` directory:

| Engine | Binary in the APK | Models it runs |
|---|---|---|
| whisper.cpp | `libwhisper-cli.so` (2.1 MB) | Whisper Tiny EN |
| Cactus `needle` | `libneedle.so` (1.6 MB) | Cactus Whistle 16M |
| transcribe.cpp v0.6.0 + worker patch | `libtranscribe-cli.so` (3.8 MB) | Cohere Transcribe 2.0 Nano & 2B + the GGUF family |

### They were run, not assumed

The desktop builds of the same three engines were run here with **the exact
model files the app downloads** and **the exact command line the app
passes**, on a spoken sample (`jfk.wav`):

| Engine | Command | Result |
|---|---|---|
| whisper.cpp | `-m ggml-tiny.en-q5_1.bin -f jfk.wav -l en --no-timestamps --suppress-nst -nth 0.85 -t 4` | "And so my fellow Americans ask not what your country can do for you. Ask what you can do for your country." (1.7 s) |
| Cactus `needle` | `--model whistle.cact --audio jfk.wav --audio-language en` | the same sentence as JSON (4.1 s) |
| transcribe.cpp | `-m moonshine-base-Q8_0.gguf --language en --threads 4 --backend cpu jfk.wav` | the same sentence (1.2 s) |
| transcribe.cpp worker | `--worker` + `{"action":"load","model_path":"cohere-transcribe-2.0-nano-Q4_K_M.gguf"}` then `{"action":"transcribe","audio_path":"jfk.wav","language":"auto","style":"clean"}` | "Ask not what your country can do for you. Ask what you can do for your country." (~0.6 s, 318 MiB mapped) |
| transcribe.cpp worker | the same protocol with `cohere-transcribe-2.0-Q4_K_M.gguf` (2B), `style: "clean"` / `"verbatim"`, `language: "auto"` / `"en"` / `"es"` | same sentence, Clean vs Verbatim punctuation differ as expected (~2.7–3.3 s, ~1.3 GB RSS) |

The transcribe.cpp output is the metadata block the app skips plus the
`text:` line the app takes — the two match exactly. The worker results were
measured on the desktop build of the same patched source (4 CPU threads) with
the exact model files the app downloads.

Three tests keep it that way (`cargo test`):

* `the_shipped_engines_know_our_options` — every option the app passes
  has to exist in the shipped binary. An option that does not exist makes
  the engine die with "unknown argument" and the transcript stays empty —
  on the phone, with no way to see why.
* `the_shipped_engines_are_android_binaries` — ELF64, ARM64 and the Android
  linker. A Linux build can never be started on a phone.
* `every_model_url_is_downloadable` (needs the network:
  `cargo test -- --ignored`) — every model URL has to deliver a real model
  file: the right size **and** the right header (GGML, GGUF or the Cactus
  container), not an HTML error page.


They are named `lib*.so` and stored compressed on purpose: that is what the
Android installer looks for, and it extracts them into the app's **native
library directory** with the execute permission. That directory is
read-only but exec-mounted — the only place where a modern Android lets an
app run a program. (The app's home directory is mounted `noexec` for apps
that target API 29+, so a binary unpacked there cannot be started at all —
that is why the engines are *not* written out at runtime.)

If the installer did not extract an engine, the app copies it out of the APK
(`ai.quickstt.app.Engine`) and starts it through the system linker
(`/system/bin/linker64`), which is the other way around the W^X rule.

## The models are real

`stt::MODELS` is the single source of truth and it only contains models one of
the bundled engines can really load on a phone:

| Model | Engine | File | Size |
|---|---|---|---|
| **Cactus Whistle 16M** (bundled in the APK) | Cactus needle | `whistle.cact` | 16.9 MB |
| **Cohere Transcribe 2.0 Nano** (456M, 14 languages, auto-detect, Clean/Verbatim) | transcribe.cpp `cohere_v2` | `cohere-transcribe-2.0-nano-Q4_K_M.gguf` | 319 MB |
| **Cohere Transcribe 2.0 (2B)** (14 languages, auto-detect, Clean/Verbatim, best accuracy) | transcribe.cpp `cohere_v2` | `cohere-transcribe-2.0-Q4_K_M.gguf` | 1.34 GB |
| Whisper Tiny EN | whisper.cpp | `ggml-tiny.en-q5_1.bin` | 32 MB |
| Moonshine Base EN | transcribe.cpp | `moonshine-base-Q8_0.gguf` | 74 MB |
| SenseVoice Small | transcribe.cpp | `SenseVoiceSmall-Q4_K_M.gguf` | 139 MB |
| Canary 180M Flash | transcribe.cpp | `canary-180m-flash-Q5_K_M.gguf` | 151 MB |
| Parakeet Unified EN 0.6B | transcribe.cpp | `parakeet-unified-en-0.6b-Q4_K_M.gguf` | 455 MB |
| Nemotron 3.5 ASR Streaming 0.6B | transcribe.cpp | `nemotron-3.5-asr-streaming-0.6b-Q4_K_M.gguf` | 473 MB |
| Qwen3-ASR 0.6B | transcribe.cpp | `Qwen3-ASR-0.6B-Q4_K_M.gguf` | 562 MB |

Cactus Whistle 16M is the **default model** and ships inside the APK
(`assets/models/whistle.cact`): it is extracted into the app's private model
directory on first launch and onloaded, so dictation works immediately with no
network and no download step. The model onloads automatically when dictation
starts, and a RAM watchdog offloads it automatically **30 seconds after you
stop speaking** (Settings → Memory). Every other model is
downloaded from the same HuggingFace sources the desktop app uses, so one
download serves both. The Models tab renders the list with the real
installed / downloading / onloaded state — there is no placeholder row and no
button that cannot work. `cargo test -- --ignored` checks that every URL is
alive and delivers the announced size.

## The floating bubble

The bubble is a `WindowManager` overlay (`TYPE_APPLICATION_OVERLAY`), so it
floats above **every** app once the user grants "Display over other apps".

### The permission

The **Enable** button opens the system page for QuickSTT itself
(`Settings.ACTION_MANAGE_OVERLAY_PERMISSION` with a `package:` URI). The
Java helper (`java/ai/quickstt/app/Overlay.java`) falls back to the list of
all apps and then to the app-info page, because several phone makers do not
implement that action the same way — and it returns the reason when no page
could be opened, so the app never pretends that a button worked.

The permission is granted *in another app*, so the app has to notice it
coming back:

* the Java helper registers an `ActivityLifecycleCallbacks` and tells Rust
  when the activity is resumed,
* and the permission is polled once a second as a fallback.

The moment the permission appears, the pill is ready to be shown from
**Settings → Floating pill** — it is never forced onto the screen and is off at
launch. (Tap **Show the pill** in Settings to summon it; tap **✕** in the pill
to discard a take.)

### The bubble itself

It is built by a small Java helper (`java/ai/quickstt/app/Bubble.java`),
because a `View.OnClickListener` cannot be created from JNI. The helper:

* draws a **48 dp translucent grey squircle icon** with a live 5-bar white
  waveform — compact, borderless, no microphone icons; one tap starts
  dictation immediately,
* smoothly morphs on press into a **borderless grey squircle bar**
  (248 × 54 dp, 23 dp radius — a pill-shaped end, never a stadium), driven by
  `Choreographer` at the display refresh rate (60/120 fps) from a rolling
  history of the real AAudio RMS level — what you see *is* the microphone,
* while recording it shows exactly two sharp, minimal buttons: **✕** stop and
  discard the take (nothing is typed or copied), and **✓** stop and type
  (or copy when no text box is focused),
* shows a round circular loading arc while the model onloads / transcribes /
  offloads — never a progress circle you cannot trust,
* can be **dragged** anywhere on the screen,
* uses the *application* context, so it survives the activity that made it,
* reports every failure back to Rust, so the app can say what went wrong
  instead of showing a bubble that is not there.

The pill **never appears at launch**: it shows up only when the user turns it
on in Settings (or on onboarding page 2).

The helper is looked up through the **Activity's class loader**, not with
`FindClass`: on a thread that was attached with `AttachCurrentThread`,
`FindClass` uses the *system* class loader and the app's own classes are
invisible to it. The JNI entry points are also bound with
`RegisterNatives` during startup, so a dex class loaded through the app's
`PathClassLoader` never fails with `UnsatisfiedLinkError`.

The classes are compiled with `javac`, turned into a `classes.dex` with `d8`
(including every inner class) and added to the APK by `build-apk.ps1`
(cargo-apk cannot put a dex into an APK). The manifest therefore needs
`android:hasCode="true"`. When the dex is missing, the app falls back to a
plain read-out bubble — it never breaks.

The bubble is *persistent* only via an explicit opt-in: the Settings tab has a
switch that keeps it on across apps. It is never shown automatically.

## Testing it on the phone

The app has to be able to prove that it works, otherwise "it looks fine" is
the only thing that can be said about it.

* **Models → Test this model** records four seconds, runs them through the
  selected engine and shows the transcript, the engine binary, the model
  file and the time the engine needed. When it fails, the reason is shown.
* **Settings → Run the self-test** reports the microphone and overlay
  permissions, all three engines and the model files with their paths.
  **Copy** puts the report on the clipboard.

Both write to logcat as well (`adb logcat | grep QuickSTT`).

The engines have to be *runnable* for any of this to work: they live in the
APK's `lib/arm64-v8a/` directory and the installer unpacks them into the
app's native library directory — the only place where Android lets an app
run a program. That needs `android:extractNativeLibs="true"` in the
manifest (it is false by default for apps that target API 23 or newer, and
then the engines stay inside the APK and can never be started). When the
installer did not unpack them, `Engine.java` unpacks one itself.

## Typing into other apps

QuickSTT ships a **standard Android voice keyboard**
(`ai.quickstt.app.QuickSttInputMethodService`, `BIND_INPUT_METHOD` — the same
API Gboard's voice typing uses):

1. The app types **live** while you speak: every partial transcript is pushed
   with `InputConnection.setComposingText()`, and
2. the final text is committed with `InputConnection.commitText()` as soon as
   recording stops — or copied once to the clipboard when no text box is
   focused.

There is no root and no signature permission — by design:

* `INJECT_EVENTS` is a **signature** permission; an installed-app grant is
  impossible without root/userdebug. It was removed from the manifest.
* `BIND_INPUT_METHOD` is the supported path for cross-app text injection.
  The cost: QuickSTT must be enabled and selected as the on-screen keyboard.
  Onboarding page 3 and **Settings → Keyboard** walk through exactly that
  (`ACTION_INPUT_METHOD_SETTINGS`, then the system input-method picker).

### Optional: Keyboard Companion (sideload only, no Play Store)

For users who keep Gboard (or any other keyboard) selected, QuickSTT also
ships an **optional, off-by-default** accessibility companion
(`ai.quickstt.app.QuickSttAccessibilityService`). This build is distributed
outside the Play Store, so the Play policy question does not apply; the
remaining friction is Android's: on Android 13+ a sideloaded app may first
need App info → ⋮ → **Allow restricted settings**, and Play Protect's
enhanced fraud protection can block internet-sideloaded APKs that declare
accessibility in some markets (ADB/USB installs are a different source).

When enabled, the companion:

* watches for a real input-method window (`TYPE_INPUT_METHOD`) **and** a
  focused editable field, and only then shows a mic pill (accessibility
  overlay — no "draw over apps" permission needed) just above the keyboard,
* starts/stops the same dictation engine as the floating pill,
* inserts the finished transcript into the focused field with
  `ACTION_SET_TEXT` (selection-aware), falling back to clipboard +
  `ACTION_PASTE`, then to plain clipboard with an explicit paste status,
* refuses password fields entirely (never inserted, copied or stored),
* can be dragged away to the bottom strip — it stays gone until the
  keyboard is hidden and shown again, and simply opening QuickSTT re-arms it.

Enable it in **Settings → Keyboard → Enable Keyboard Companion**.

### Drag-to-remove floating pill

The always-on floating pill can be dragged anywhere; while dragging, a
bottom-centre ✕ target appears — drop the pill on it and it goes away
(until the keyboard cycles). Opening QuickSTT again re-arms it
automatically (`Bubble.onAppForegrounded`).

## The QuickSTT Keyboard (Gboard-style IME)

Selecting **QuickSTT Keyboard** as the on-screen keyboard replaces the stock
keyboard with a full custom keyboard that has local speech-to-text built in.

* **Layout** — QWERTY (EN/ES/IT/PT/NL/PL/VI/ZH/JA/KO), AZERTY (FR), QWERTZ
  (DE), QWERTY+Ñ (ES), Greek, Arabic (RTL letters), and Devanagari (HI).
  Dedicated `?123` / `=\<` symbol layers with a second page of symbols, an
  optional number row, and long-press accent/alternate popups for every key.
* **Typing** — key preview bubbles, haptic + optional click sound, auto-caps
  and double-space period, 3-slot next-word suggestions with a learned
  personal dictionary, glide typing over the letter keys, spacebar
  drag-to-move-cursor, backspace swipe-left to delete a word and hold-to-repeat.
* **Gboard details** — one-handed mode (left/right with flip/expand rail),
  compact / normal / tall heights, four themes (Gboard Dark, Gboard Light,
  AMOLED Black and Slate Mint), dedicated emoji panel with recents/categories,
  clipboard panel (pinned + history), email/URL context keys (`@`, `/`,
  `.com`), action-aware Enter key (search/go/send/next/done).
* **Local STT in the keyboard** — the mic button in the toolbar (or the mic
  in the suggestion strip) opens the inline **Voice panel**: a pulsing mic orb
  driven by the real microphone RMS, a 17-bar live waveform, circular loading
  arcs while the model onloads/transcribes, live partial transcript preview,
  and the transcript is typed live into the focused field with
  `InputConnection.setComposingText()` and committed on stop (or discarded
  with ✕). Space / backspace / enter stay available without leaving the panel.
* **Models & languages without leaving the keyboard** — the toolbar's model
  chip opens the in-keyboard **Speech Models** sheet: Cohere Transcribe 2.0
  Nano and 2B, Cactus Whistle (built in), Whisper, Moonshine, SenseVoice,
  Canary, Parakeet, Nemotron, Qwen3-ASR, plus any connected Cloud API.
  Download (with live progress, speed, ETA and Cancel), switch, see what is in
  RAM, or Free RAM — all inside the keyboard. The language chip and the voice
  panel's style pill switch the 16 keyboard/STT languages and the Cohere
  `Clean` / `Verbatim` transcript style.
* **Quick menu (⊞)** — theme cycle, number row, one-handed mode, glide,
  suggestions, haptics, height, switch back to the previous keyboard, open
  the app.
* **Settings sync** — every keyboard preference is stored in the same
  `settings.json` as the rest of the app (atomic writes) and synced live both
  ways between the Slint dashboard and the keyboard.

While QuickSTT Keyboard is active, the floating pill stays out of the way
(`Bubble.onImeActive`). When QuickSTT is *not* the active keyboard, the
floating pill still works (tap to dictate) and the finished transcript is
copied to the clipboard — tap the text field and paste. **Keyboard Playground**
(`KeyboardPlaygroundActivity`, opened from the dashboard) is a native EditText
test screen that shows whether the IME is enabled/selected and lets you start
typing or dictating immediately. As a fast on-device spot check, Listen →
**Send test line to the focused text box** types `QuickSTT ✓ — typing works.`
through the same path.

### The bundled transcribe.cpp engine

`prebuilt/transcribe-cli-arm64-v8a` is transcribe.cpp **v0.6.0** (which adds
the Cohere Transcribe 2.0 `cohere_v2` architecture) plus one small patch,
kept in `patches/transcribe-cli-worker.patch`: a persistent `--worker` JSON-line
mode (stdin/stdout) that keeps the GGUF model and session resident in RAM
across utterances. The app uses that mode for every `transcribe.cpp` model
(Cohere 2.0 Nano/2B, Moonshine, SenseVoice, Canary, Parakeet, Nemotron,
Qwen3-ASR); if the worker ever fails, it falls back to a one-shot invocation
with the same `--language` / `--style` flags.

Rebuild it with the Android NDK (arm64-v8a):

```bash
git clone https://github.com/handy-computer/transcribe.cpp
cd transcribe.cpp && git checkout v0.6.0 && git apply ../android/patches/transcribe-cli-worker.patch
cmake -S . -B build-android -DCMAKE_TOOLCHAIN_FILE="$ANDROID_NDK/build/cmake/android.toolchain.cmake" \
  -DANDROID_ABI=arm64-v8a -DANDROID_PLATFORM=android-26 -DCMAKE_BUILD_TYPE=Release \
  -DGGML_NATIVE=OFF -DTRANSCRIBE_USE_OPENMP=OFF -DTRANSCRIBE_BUILD_TESTS=OFF \
  -DTRANSCRIBE_BUILD_TOOLS=OFF -DTRANSCRIBE_BUILD_EXAMPLES=ON -DTRANSCRIBE_VULKAN=OFF -DGGML_CURL=OFF
cmake --build build-android --target transcribe-cli -j
cp build-android/bin/transcribe-cli android/prebuilt/transcribe-cli-arm64-v8a
```

Both Cohere 2.0 models were run through this exact worker protocol on the
spoken JFK sample: Nano returns the sentence in ~0.6 s (5× realtime on 4 CPU
threads); 2B returns it in ~2.7–3.3 s with ~1.3 GB RSS, and `verbatim` vs
`clean` produce the expected punctuation differences.

## Four traps that made every button look dead

All of them were found by reading the platform crates and fixed in
`src/platform.rs` / `src/stt.rs`:

1. **`ndk-context` hands out the `Application`, not the `Activity`.**
   `android-activity` 0.6 initialises the ndk context with
   `Application.getApplication()`. An `Application` has **no**
   `requestPermissions()`, **no** `startActivity()` and **no** `window` system
   service — calling them raises a Java `NoSuchMethodError` that the JNI layer
   swallows, so the button did nothing at all. The Activity now comes from
   `AndroidApp::activity_as_ptr()`.
2. **`requestPermissions()` and `startActivity()` must run on the UI thread.**
   The Slint event loop runs on android-activity's own `android_main` thread,
   not the Java UI thread. Every such call is dispatched with
   `AndroidApp::run_on_java_main_thread()`.
3. **The manifest had no `INTERNET` permission.** Without it every socket
   fails, so the model download could never start — the button looked dead
   even though the code was right. It is declared in `Cargo.toml` now, next
   to `ACCESS_NETWORK_STATE`.
4. **The app's home directory is `noexec`.** Since Android 10 the files
   directory of an app that targets API 29+ is mounted `noexec`, so an
   engine binary unpacked there cannot be started ("Permission denied").
   The engines are therefore *shipped* in the APK's `lib/arm64-v8a/`
   directory: the installer extracts them into the app's **native library
   directory**, which is read-only but exec-mounted. (Unpacking them at
   runtime into the files directory would have produced exactly the
   "Permission denied" the transcription kept failing with.)

The app also polls `checkSelfPermission` while a dialog is open, so the setup
card advances to "Test mic" as soon as the user grants the permission — and
the overlay permission is picked up when the user comes back from the system
settings.

## How it works

1. **Capture** — `src/aaudio.c` wraps the NDK's AAudio recording API (cpal has
   no Android backend). It records 16 kHz mono float, which is exactly what
   whisper.cpp wants, so no resampling is needed. `src/audio.rs` is the Rust
   side (start / read / stop + level metering + WAV writing).
2. **Conditioning** — `src/conditioner.rs` (the same algorithm as the
   desktop) removes the DC offset with a 20 Hz high-pass, soft-limits the
   signal and watches the raw rail fraction. A clipped microphone is
   reported ("Input clipped — lower the mic gain") and a silent one ("No
   signal from the microphone") instead of producing a bogus transcript.
   The **"Test mic"** button in the setup card opens the mic for a second
   and reports the level, so the user can check the input without
   recording.
3. **Transcribe** — the engine for the chosen model runs out of the app's
   native library directory (where the installer put it). The GGUF engines
   stay resident in a persistent `transcribe-cli --worker` process, so a
   turn does not pay the model-load cost again; the other engines run once
   per turn with a 120 s deadline, so a broken model cannot freeze the app.
   A silent take is rejected *before* the engine runs (whisper
   hallucinates short words on noise-only audio).
4. **Model** — Cactus Whistle 16M is bundled in the APK and installed on
   first launch. Every other model is downloaded from the same HuggingFace
   source the desktop app uses. The transfer is done by the **Android HTTP
   stack** (`ai.quickstt.app.ModelDownloader`, `HttpURLConnection`): the
   number of bytes that really arrived is reported into the app, an
   interrupted download continues where it stopped (a `Range` request), and
   only a **complete** file is moved into place — a truncated model is worse
   than no model at all, because the engine would fail on it. The choice is
   remembered between launches.
5. **Result** — the transcript is shown in the app, pushed into History and
   copied to the system clipboard, so it can be pasted into any app. If
   another app is in front, the text is also *typed* into it (see above).
6. **Floating bubble** — the overlay described above.
7. **Background** — the bubble is started together with a **foreground
   service** (`ai.quickstt.app.SpeechService`, type `microphone`): it keeps
   the process alive while the user works in another app and shows a small
   notification that says what it is for. The service needs the app to be
   exempt from the battery restrictions, which the Settings tab offers
   (`Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS`, the app's own
   page first and the list of all apps as the fallback — the same flow the
   reference app uses).

## The manifest

cargo-apk generates a manifest that can only describe an activity, and
QuickSTT needs a **service** (the foreground service above). So the APK is
finished by hand:

- `AndroidManifest.xml` in this folder is the real manifest — the
  permissions, the activity with `android.app.lib_name`, and the service
  with its type. It is compiled with `aapt2 link` and the result replaces
  the manifest in the APK.
- `build-apk.ps1` (and the CI) do that: javac → d8 → `aapt2 link` → the dex,
  the manifest and the engines go into the APK → zipalign → apksigner.

The manifest is also where `android:extractNativeLibs="true"` lives: it is
false by default for apps that target API 23 or newer, and then the speech
engines stay inside the APK where they can never be started.

## Build

Toolchain used and verified on this machine:

- JDK 21 (`JAVA_HOME`)
- Android SDK + NDK **27.3.13750724**
- Rust targets: `aarch64-linux-android`, `armv7-linux-androideabi`, `x86_64-linux-android`
- `cargo-apk 0.10`

### The release APK

`build-apk.ps1` does the whole thing — cargo-apk cannot add a dex to the
APK, so the APK is finished by hand:

```powershell
cd android
.\build-apk.ps1            # release APK, signed with quickstt-release.jks
.\build-apk.ps1 -Debug     # debug build, unsigned
```

On Linux (and in CI) the same pipeline is available as a shell script:

```bash
cd android
ANDROID_HOME=/path/to/sdk ANDROID_NDK_ROOT=/path/to/ndk ./build-apk.sh
# -> target/dex-linux/quickstt-android.apk
```

It picks the newest installed platform and build-tools, compiles every
`java/ai/quickstt/app/*.java` helper, and signs with `quickstt-release.jks`
(or `$QS_KEYSTORE`; when neither exists it generates a throwaway key so the
APK is installable for local testing).

By default `build-apk.sh` (like the CI release workflow and
`build-apk.ps1 -CoreOnly`) produces the **Core** manifest: the optional
Keyboard Companion accessibility service is stripped, because Play Protect's
enhanced fraud protection blocks internet-sideloaded APKs that declare
`BIND_ACCESSIBILITY_SERVICE`. The QuickSTT Keyboard IME and all local STT
features are unaffected. Pass `--full` to keep the accessibility service.

The steps are: `javac` → `d8` → `cargo apk build` → add `classes.dex` →
`zipalign -p 4` → `apksigner sign`.

> **JDK 21 + build-tools:** Slint's Android backend runs `d8` while building.
> The `d8` shipped in build-tools 34.0.0 crashes on JDK 21 class files
> (NullPointerException in R8); install build-tools **35.0.0** (or newer) and
> the build script picks it automatically. JDK 17 works with 34.0.0.

`ANDROID_HOME` must point at the **SDK root** (not `platform-tools`); the
script finds the SDK itself and only uses the environment variable when it
really is an SDK.

`--lib` is required: the GUI is the cdylib's `android_main`, and cargo-apk
otherwise also tries to package the desktop `examples/preview.rs`.

Install on a device (USB debugging):

```powershell
adb install -r target\release\apk\quickstt-android.apk
```

The manifest is generated from `[package.metadata.android]` in `Cargo.toml` —
cargo-apk 0.10 ignores a hand-written `AndroidManifest.xml`. The eleven
permissions (internet, mic, foreground service, overlay, notifications, wake
lock, vibrate, battery-optimization exemption) are declared there and verified
with `aapt2 dump badging`. There is **no** SMS, notification-listener or
input-injection permission. Services: the foreground `SpeechService`, the
`BIND_INPUT_METHOD` voice keyboard, and the optional (off-by-default,
sideload-only) `BIND_ACCESSIBILITY_SERVICE` Keyboard Companion described
above.

Preview the exact same UI on Windows/Linux without a device:

```powershell
cd android
cargo run --example preview
```

### Rebuilding the embedded engines

The APK ships three binaries in `prebuilt/`. All of them are cross-compiled
with the NDK toolchain file, with `GGML_NATIVE=OFF` (a native build crashes
with SIGILL on many phones) and stripped.

```powershell
$ndk = "$env:LOCALAPPDATA\Android\Sdk\ndk\27.3.13750724"
$toolchain = "$ndk/build/cmake/android.toolchain.cmake"

# whisper.cpp (the Whisper models)
cmake -S $env:TEMP\whisper.cpp -B $env:TEMP\whisper-android -G Ninja `
  -DCMAKE_TOOLCHAIN_FILE=$toolchain `
  -DANDROID_ABI=arm64-v8a -DANDROID_PLATFORM=android-26 -DCMAKE_BUILD_TYPE=Release `
  -DWHISPER_BUILD_TESTS=OFF -DWHISPER_BUILD_EXAMPLES=ON -DBUILD_SHARED_LIBS=OFF `
  -DGGML_NATIVE=OFF -DGGML_OPENMP=OFF
cmake --build $env:TEMP\whisper-android --target whisper-cli

# transcribe.cpp (the GGUF family) — the source lives in third_party/
cmake -S ..\third_party\transcribe.cpp -B $env:TEMP\tc-android -G Ninja `
  -DCMAKE_TOOLCHAIN_FILE=$toolchain `
  -DANDROID_ABI=arm64-v8a -DANDROID_PLATFORM=android-26 -DCMAKE_BUILD_TYPE=Release `
  -DGGML_NATIVE=OFF -DTRANSCRIBE_USE_OPENMP=OFF -DTRANSCRIBE_BUILD_TESTS=OFF `
  -DTRANSCRIBE_BUILD_TOOLS=OFF -DTRANSCRIBE_VULKAN=OFF -DGGML_CURL=OFF
cmake --build $env:TEMP\tc-android --target transcribe-cli

# strip and copy
$strip = "$ndk/toolchains/llvm/prebuilt/windows-x86_64/bin/llvm-strip.exe"
& $strip --strip-all "$env:TEMP\whisper-android\bin\whisper-cli"
& $strip --strip-all "$env:TEMP\tc-android\bin\transcribe-cli"
```

The Cactus engine is downloaded from the Cactus Compute release
(`Cactus-Compute/needle3`, `android-arm64/needle`).

## Why the UI differs from the desktop

- **Bottom navigation** instead of a collapsible sidebar: one-handed reach.
- **Record orb in the lower third**: the thumb rests there; the top of a phone
  is out of reach.
- **No dense tables**: model rows are 86 DIP cards, settings rows 62 DIP.
- **No hover/pressed micro-states**: touch has no hover, so state is carried by
  colour, fill and the breathing ring.

### Slint layout rules the scene follows

Getting these wrong is what made the first phone build look broken (words in
the wrong place, cards hanging off the screen):

- A layout inside a plain `Rectangle` does **not** stretch to the rectangle —
  it keeps its own size and floats in the middle. Nested layouts bind
  `width: parent.width` (or `100%` inside a `ScrollView`).
- A row inside a **padded** layout must **not** bind its width: the layout
  already hands out the padded width, and an explicit width overrides the
  padding and overflows the card.
- `Text` is centred inside its slot by default → every piece of body text sets
  `horizontal-alignment: left`.
- A layout's `alignment` is the **main axis**: for a `HorizontalLayout` that
  is horizontal, so `alignment: center` centres the row. Use
  `cross-axis-alignment: center` to centre the items vertically.
- A layout whose children all have `vertical-stretch: 0` **shares the leftover
  space equally between them** — a short page would blow its cards up to
  full height. Every scrolling page therefore ends with a
  `Rectangle { vertical-stretch: 1; }` sponge, and the page itself uses
  `alignment: start` so the content starts at the top.
- Long texts wrap or elide — a long text must never widen the layout.


## Next steps (in order)

1. **Always-on wake word**: a Java foreground service that keeps the mic open
   in the background. cargo-apk can only declare one activity, so the service
   has to be added to the manifest by hand (the dex pipeline already makes
   that possible).
2. **More whisper models**: the engine is model-agnostic — adding Whisper Base
   or the multilingual Whisper models only needs a catalog entry.
3. **On-device verification of the API path**: exercise Groq/OpenAI/Deepgram
   with real keys on a phone (compile- and logic-verified only so far; see
   `ANDROID_PERFECTION_REPORT.md`).

Done since this list was written: durable history, persisted settings with
configurable idle offload (15–900 s), cloud API providers, desktop-theme
retheme. Full audit: `ANDROID_PERFECTION_REPORT.md`.
