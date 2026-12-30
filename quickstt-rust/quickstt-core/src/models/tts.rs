//! Kyutai Pocket TTS text-to-speech engine (default voice: Eve).
//!
//! Runs the official Pocket TTS English 2026-04 INT8 ONNX pipeline
//! (`text_conditioner.onnx`, `flow_lm_main_int8.onnx`, `flow_lm_flow_int8.onnx`,
//! `mimi_decoder_int8.onnx`) with Eve's precomputed transformer state
//! (`embeddings/eve.safetensors`) natively in Rust via Microsoft ONNX Runtime
//! dynamic C FFI (`libloading`, isolated from `ort-tract` wakeword globals) and
//! outputs 24 kHz mono audio directly to speakers via `cpal`.

use crate::models::fetch;
use anyhow::{Context, Result};
use libloading::Library;
use std::collections::HashMap;
use std::ffi::{c_void, CStr, CString};
use std::os::raw::c_char;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, OnceLock};
use tracing::{info, warn};

const ONNX_BASE_URL: &str =
    "https://huggingface.co/KevinAHM/pocket-tts-onnx/resolve/main/onnx/english_2026-04";
const KYUTAI_BASE_URL: &str =
    "https://huggingface.co/kyutai/pocket-tts-without-voice-cloning/resolve/main/languages/english_2026-04";

/// Every speaker embedding published with the official Kyutai english
/// bundle. The engine (ONNX graph, ~125 MB) is ONE download; a voice is a
/// small (~4-8 MB) `.safetensors` the user can pick and download separately.
/// Order matches the upstream repo listing; Eve stays the default.
pub const TTS_VOICES: &[&str] = &[
    "eve",
    "alba",
    "anna",
    "azelma",
    "bill_boerst",
    "caro_davy",
    "charles",
    "cosette",
    "daan",
    "eponine",
    "estelle",
    "fantine",
    "george",
    "giovanni",
    "jane",
    "javert",
    "jean",
    "juergen",
    "lola",
    "marius",
    "mary",
    "michael",
    "paul",
    "peter_yearsley",
    "rafael",
    "stuart_bell",
    "vera",
];

pub const DEFAULT_TTS_VOICE: &str = "eve";

/// Human label for a voice id: `bill_boerst` → `Bill Boerst`.
pub fn voice_label(id: &str) -> String {
    id.split('_')
        .map(|part| {
            let mut c = part.chars();
            match c.next() {
                Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// ONNX Runtime shared library, fetched from the `csukuangfj/onnxruntime-libs`
/// mirror (the upstream `microsoft/onnxruntime` release URLs the old code used
/// are gone — HTTP 404 on every platform, which is why Pocket TTS never went
/// "ready" on Linux Mint). The Linux builds are `glibc2_17`, so the same
/// download works on Debian/Ubuntu/Mint, Fedora, Arch, openSUSE, Gentoo — any
/// distro with glibc ≥ 2.17 — and the Windows archives ship the official DLL
/// for both x64 and ARM64.
const ONNXRUNTIME_TAG: &str = "v1.23.2";
const ONNXRUNTIME_BASE: &str =
    "https://github.com/csukuangfj/onnxruntime-libs/releases/download";

/// Platform-specific ONNX Runtime archives, most-preferred first. Both
/// `.zip` (Linux/macOS) and `.tar.bz2` (Windows) are handled.
fn onnxruntime_archives() -> Vec<&'static str> {
    if cfg!(target_os = "windows") {
        if cfg!(target_arch = "aarch64") {
            vec![
                "onnxruntime-win-arm64-MD-Release-1.23.2.tar.bz2",
                "onnxruntime-win-arm64-MD-MinSizeRel-1.23.2.tar.bz2",
            ]
        } else {
            vec![
                "onnxruntime-win-x64-MD-Release-1.23.2.tar.bz2",
                "onnxruntime-win-x64-MD-MinSizeRel-1.23.2.tar.bz2",
            ]
        }
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            vec!["onnxruntime-osx-arm64-1.23.2.zip"]
        } else {
            vec!["onnxruntime-osx-x86_64-1.23.2.zip"]
        }
    } else if cfg!(target_arch = "aarch64") {
        vec![
            "onnxruntime-linux-aarch64-glibc2_17-Release-1.23.2.zip",
            "onnxruntime-linux-aarch64-glibc2_17-MinSizeRel-1.23.2.zip",
        ]
    } else {
        vec![
            "onnxruntime-linux-x64-glibc2_17-Release-1.23.2.zip",
            "onnxruntime-linux-x64-glibc2_17-MinSizeRel-1.23.2.zip",
        ]
    }
}

const SAMPLE_RATE: u32 = 24_000;
const LATENT_DIM: usize = 32;
const COND_DIM: usize = 1024;
const TEMP: f32 = 0.7;

/// Directory storing Pocket TTS ONNX weights + Eve voice prompt.
pub fn tts_dir() -> PathBuf {
    crate::models::catalog::models_root().join("tts/pocket_tts_eve")
}

// ── Pure Rust ONNX Runtime C API (v17 ABI prefix, loaded dynamically) ────────

#[cfg(target_os = "windows")]
type OsChar = u16;
#[cfg(not(target_os = "windows"))]
type OsChar = c_char;

type OrtStatusPtr = *mut c_void;

#[repr(C)]
struct OrtApiBase {
    get_api: unsafe extern "system" fn(version: u32) -> *const *const c_void,
    get_version_string: unsafe extern "system" fn() -> *const c_char,
}

#[allow(dead_code)]
const ORT_TYPE_FLOAT: i32 = 1;
#[allow(dead_code)]
const ORT_TYPE_INT64: i32 = 7;
#[allow(dead_code)]
const ORT_TYPE_BOOL: i32 = 9;

// Exact non-wasm field indices from `ort-sys 2.0.0-rc.11` `OrtApi`:
const IDX_GET_ERROR_MESSAGE: usize = 2;
const IDX_CREATE_ENV: usize = 3;
const IDX_DISABLE_TELEMETRY: usize = 6;
const IDX_CREATE_SESSION: usize = 7;
const IDX_RUN: usize = 9;
const IDX_CREATE_SESSION_OPTIONS: usize = 10;
const IDX_SET_GRAPH_OPT_LEVEL: usize = 23;
const IDX_SET_INTRA_OP_THREADS: usize = 24;
const IDX_SET_INTER_OP_THREADS: usize = 25;
const IDX_SESSION_GET_OUTPUT_COUNT: usize = 31;
const IDX_SESSION_GET_OUTPUT_NAME: usize = 37;
const IDX_CREATE_TENSOR_WITH_DATA: usize = 49;
const IDX_GET_TENSOR_MUTABLE_DATA: usize = 51;
const IDX_GET_DIMENSIONS_COUNT: usize = 61;
const IDX_GET_DIMENSIONS: usize = 62;
const IDX_GET_TENSOR_SHAPE_ELEMENT_COUNT: usize = 64;
const IDX_GET_TENSOR_TYPE_AND_SHAPE: usize = 65;
const IDX_CREATE_CPU_MEMORY_INFO: usize = 69;
const IDX_GET_ALLOCATOR_DEFAULT: usize = 78;
const IDX_RELEASE_ENV: usize = 92;
const IDX_RELEASE_STATUS: usize = 93;
const IDX_RELEASE_MEMORY_INFO: usize = 94;
const IDX_RELEASE_SESSION: usize = 95;
const IDX_RELEASE_VALUE: usize = 96;
const IDX_RELEASE_TENSOR_INFO: usize = 99;
const IDX_RELEASE_SESSION_OPTIONS: usize = 100;

struct OrtBindings {
    _lib: Library,
    table: *const *const c_void,
    env: *mut c_void,
    mem_info: *mut c_void,
    allocator: *mut c_void,
}

// SAFETY: Access is serialized inside `PocketTtsRuntime` behind `Mutex`.
unsafe impl Send for OrtBindings {}

impl Drop for OrtBindings {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_info.is_null() {
                let rel: unsafe extern "system" fn(*mut c_void) =
                    std::mem::transmute(*self.table.add(IDX_RELEASE_MEMORY_INFO));
                rel(self.mem_info);
            }
            if !self.env.is_null() {
                let rel: unsafe extern "system" fn(*mut c_void) =
                    std::mem::transmute(*self.table.add(IDX_RELEASE_ENV));
                rel(self.env);
            }
        }
    }
}

impl OrtBindings {
    unsafe fn fn_ptr<T: Copy>(&self, idx: usize) -> T {
        std::mem::transmute_copy(&*self.table.add(idx))
    }

    unsafe fn check(&self, status: OrtStatusPtr) -> Result<()> {
        if status.is_null() {
            return Ok(());
        }
        let get_msg: unsafe extern "system" fn(*const c_void) -> *const c_char =
            self.fn_ptr(IDX_GET_ERROR_MESSAGE);
        let rel_status: unsafe extern "system" fn(*mut c_void) = self.fn_ptr(IDX_RELEASE_STATUS);
        let msg = CStr::from_ptr(get_msg(status)).to_string_lossy().into_owned();
        rel_status(status);
        anyhow::bail!("ONNX Runtime error: {}", msg)
    }

    fn load(dylib_path: &Path) -> Result<Self> {
        let lib = unsafe {
            Library::new(dylib_path)
                .with_context(|| format!("Failed to load {}", dylib_path.display()))?
        };
        unsafe {
            let get_base: unsafe extern "system" fn() -> *const OrtApiBase = *lib
                .get(b"OrtGetApiBase\0")
                .context("OrtGetApiBase symbol missing")?;
            let base = &*get_base();
            let ver = CStr::from_ptr((base.get_version_string)())
                .to_string_lossy()
                .into_owned();
            // Request API v17 (compatible across ORT 1.17 .. 1.24+).
            let table = (base.get_api)(17);
            if table.is_null() {
                anyhow::bail!("OrtGetApi(17) returned NULL for ORT version {}", ver);
            }
            info!("Pocket TTS loaded ONNX Runtime v{} ({})", ver, dylib_path.display());

            let create_env: unsafe extern "system" fn(i32, *const c_char, *mut *mut c_void) -> OrtStatusPtr =
                std::mem::transmute(*table.add(IDX_CREATE_ENV));
            let disable_tel: unsafe extern "system" fn(*const c_void) -> OrtStatusPtr =
                std::mem::transmute(*table.add(IDX_DISABLE_TELEMETRY));
            let create_mem: unsafe extern "system" fn(i32, i32, *mut *mut c_void) -> OrtStatusPtr =
                std::mem::transmute(*table.add(IDX_CREATE_CPU_MEMORY_INFO));
            let get_alloc: unsafe extern "system" fn(*mut *mut c_void) -> OrtStatusPtr =
                std::mem::transmute(*table.add(IDX_GET_ALLOCATOR_DEFAULT));

            let logid = CString::new("quickstt-tts")?;
            let (mut env, mut mem_info, mut allocator) =
                (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
            let mut obj = Self {
                _lib: lib,
                table,
                env: std::ptr::null_mut(),
                mem_info: std::ptr::null_mut(),
                allocator: std::ptr::null_mut(),
            };
            let st = create_env(3 /* ERROR */, logid.as_ptr(), &mut env);
            obj.check(st)?;
            obj.env = env;
            let _ = disable_tel(obj.env);
            let st = create_mem(1 /* OrtArenaAllocator */, 0 /* OrtMemTypeDefault */, &mut mem_info);
            obj.check(st)?;
            obj.mem_info = mem_info;
            let st = get_alloc(&mut allocator);
            obj.check(st)?;
            obj.allocator = allocator;
            Ok(obj)
        }
    }

    fn create_session(&self, model_path: &Path, threads: i32) -> Result<OrtSessionWrap> {
        unsafe {
            let create_opts: unsafe extern "system" fn(*mut *mut c_void) -> OrtStatusPtr =
                self.fn_ptr(IDX_CREATE_SESSION_OPTIONS);
            let rel_opts: unsafe extern "system" fn(*mut c_void) =
                self.fn_ptr(IDX_RELEASE_SESSION_OPTIONS);
            let set_opt_lvl: unsafe extern "system" fn(*mut c_void, i32) -> OrtStatusPtr =
                self.fn_ptr(IDX_SET_GRAPH_OPT_LEVEL);
            let set_intra: unsafe extern "system" fn(*mut c_void, i32) -> OrtStatusPtr =
                self.fn_ptr(IDX_SET_INTRA_OP_THREADS);
            let set_inter: unsafe extern "system" fn(*mut c_void, i32) -> OrtStatusPtr =
                self.fn_ptr(IDX_SET_INTER_OP_THREADS);
            let create_sess: unsafe extern "system" fn(*const c_void, *const OsChar, *const c_void, *mut *mut c_void) -> OrtStatusPtr =
                self.fn_ptr(IDX_CREATE_SESSION);

            let mut opts: *mut c_void = std::ptr::null_mut();
            self.check(create_opts(&mut opts))?;

            let res = (|| -> Result<OrtSessionWrap> {
                self.check(set_opt_lvl(opts, 99 /* ORT_ENABLE_ALL */))?;
                self.check(set_intra(opts, threads.max(1)))?;
                self.check(set_inter(opts, 1))?;

                let os_path = to_os_string(model_path);
                let mut sess: *mut c_void = std::ptr::null_mut();
                self.check(create_sess(self.env, os_path.as_ptr(), opts, &mut sess))?;

                let get_out_cnt: unsafe extern "system" fn(*const c_void, *mut usize) -> OrtStatusPtr =
                    self.fn_ptr(IDX_SESSION_GET_OUTPUT_COUNT);
                let get_out_name: unsafe extern "system" fn(*const c_void, usize, *mut c_void, *mut *mut c_char) -> OrtStatusPtr =
                    self.fn_ptr(IDX_SESSION_GET_OUTPUT_NAME);

                let mut out_count = 0usize;
                self.check(get_out_cnt(sess, &mut out_count))?;
                let mut out_names = Vec::with_capacity(out_count);
                for i in 0..out_count {
                    let mut name_ptr: *mut c_char = std::ptr::null_mut();
                    self.check(get_out_name(sess, i, self.allocator, &mut name_ptr))?;
                    let name = CStr::from_ptr(name_ptr).to_string_lossy().into_owned();
                    out_names.push(CString::new(name)?);
                }

                Ok(OrtSessionWrap {
                    ptr: sess,
                    table: self.table,
                    output_names: out_names,
                })
            })();
            rel_opts(opts);
            res
        }
    }
}

struct OrtSessionWrap {
    ptr: *mut c_void,
    table: *const *const c_void,
    output_names: Vec<CString>,
}

unsafe impl Send for OrtSessionWrap {}

impl Drop for OrtSessionWrap {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                let rel: unsafe extern "system" fn(*mut c_void) =
                    std::mem::transmute(*self.table.add(IDX_RELEASE_SESSION));
                rel(self.ptr);
            }
        }
    }
}

#[derive(Clone)]
enum TensorData {
    F32 { shape: Vec<i64>, data: Vec<f32> },
    I64 { shape: Vec<i64>, data: Vec<i64> },
    Bool { shape: Vec<i64>, data: Vec<u8> },
}

impl TensorData {
    fn zeros(shape: &[i64], dtype: &str, fill: &str) -> Self {
        let count: usize = shape.iter().map(|&d| d.max(0) as usize).product();
        match dtype {
            "int64" => TensorData::I64 {
                shape: shape.to_vec(),
                data: if fill == "ones" { vec![1; count] } else { vec![0; count] },
            },
            "bool" => TensorData::Bool {
                shape: shape.to_vec(),
                data: if fill == "ones" { vec![1; count] } else { vec![0; count] },
            },
            _ => TensorData::F32 {
                shape: shape.to_vec(),
                data: match fill {
                    "nan" => vec![f32::NAN; count],
                    "ones" => vec![1.0; count],
                    _ => vec![0.0; count],
                },
            },
        }
    }
}

#[cfg(target_os = "windows")]
fn to_os_string(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(not(target_os = "windows"))]
fn to_os_string(p: &Path) -> Vec<c_char> {
    let s = p.to_string_lossy();
    CString::new(s.as_ref())
        .unwrap_or_default()
        .into_bytes_with_nul()
        .into_iter()
        .map(|b| b as c_char)
        .collect()
}

fn run_ort(
    ort: &OrtBindings,
    session: &OrtSessionWrap,
    inputs: &[(&str, &TensorData)],
) -> Result<Vec<TensorData>> {
    unsafe {
        let create_tensor: unsafe extern "system" fn(
            *const c_void, *mut c_void, usize, *const i64, usize, i32, *mut *mut c_void,
        ) -> OrtStatusPtr = ort.fn_ptr(IDX_CREATE_TENSOR_WITH_DATA);
        let rel_val: unsafe extern "system" fn(*mut c_void) = ort.fn_ptr(IDX_RELEASE_VALUE);
        let run_fn: unsafe extern "system" fn(
            *mut c_void, *const c_void, *const *const c_char, *const *const c_void, usize,
            *const *const c_char, usize, *mut *mut c_void,
        ) -> OrtStatusPtr = ort.fn_ptr(IDX_RUN);
        let get_mut_data: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> OrtStatusPtr =
            ort.fn_ptr(IDX_GET_TENSOR_MUTABLE_DATA);
        let get_tinfo: unsafe extern "system" fn(*const c_void, *mut *mut c_void) -> OrtStatusPtr =
            ort.fn_ptr(IDX_GET_TENSOR_TYPE_AND_SHAPE);
        let get_dims_cnt: unsafe extern "system" fn(*const c_void, *mut usize) -> OrtStatusPtr =
            ort.fn_ptr(IDX_GET_DIMENSIONS_COUNT);
        let get_dims: unsafe extern "system" fn(*const c_void, *mut i64, usize) -> OrtStatusPtr =
            ort.fn_ptr(IDX_GET_DIMENSIONS);
        let get_elem_cnt: unsafe extern "system" fn(*const c_void, *mut usize) -> OrtStatusPtr =
            ort.fn_ptr(IDX_GET_TENSOR_SHAPE_ELEMENT_COUNT);
        let rel_tinfo: unsafe extern "system" fn(*mut c_void) = ort.fn_ptr(IDX_RELEASE_TENSOR_INFO);

        // Allocate dummy alignment buffer for 0-element tensors so p_data is non-null.
        let mut dummy_buf = [0u64; 2];
        let dummy_ptr = dummy_buf.as_mut_ptr() as *mut c_void;

        let mut c_names: Vec<CString> = Vec::with_capacity(inputs.len());
        let mut ort_inputs: Vec<*mut c_void> = Vec::with_capacity(inputs.len());

        // Zero-copy tensor wrapping: ORT reads input data synchronously during
        // `run_fn` and never mutates input tensors, so borrowing `data` directly
        // eliminates ~1,500 heap clones per synthesis call.
        for (name, td) in inputs {
            c_names.push(CString::new(*name)?);
            let mut val: *mut c_void = std::ptr::null_mut();
            match td {
                TensorData::F32 { shape, data } => {
                    let ptr = if data.is_empty() {
                        dummy_ptr
                    } else {
                        data.as_ptr() as *mut c_void
                    };
                    let bytes = data.len() * std::mem::size_of::<f32>();
                    let st = create_tensor(
                        ort.mem_info,
                        ptr,
                        bytes,
                        shape.as_ptr(),
                        shape.len(),
                        ORT_TYPE_FLOAT,
                        &mut val,
                    );
                    if let Err(e) = ort.check(st) {
                        for p in ort_inputs { rel_val(p); }
                        return Err(e);
                    }
                }
                TensorData::I64 { shape, data } => {
                    let ptr = if data.is_empty() {
                        dummy_ptr
                    } else {
                        data.as_ptr() as *mut c_void
                    };
                    let bytes = data.len() * std::mem::size_of::<i64>();
                    let st = create_tensor(
                        ort.mem_info,
                        ptr,
                        bytes,
                        shape.as_ptr(),
                        shape.len(),
                        ORT_TYPE_INT64,
                        &mut val,
                    );
                    if let Err(e) = ort.check(st) {
                        for p in ort_inputs { rel_val(p); }
                        return Err(e);
                    }
                }
                TensorData::Bool { shape, data } => {
                    let ptr = if data.is_empty() {
                        dummy_ptr
                    } else {
                        data.as_ptr() as *mut c_void
                    };
                    let bytes = data.len();
                    let st = create_tensor(
                        ort.mem_info,
                        ptr,
                        bytes,
                        shape.as_ptr(),
                        shape.len(),
                        ORT_TYPE_BOOL,
                        &mut val,
                    );
                    if let Err(e) = ort.check(st) {
                        for p in ort_inputs { rel_val(p); }
                        return Err(e);
                    }
                }
            }
            ort_inputs.push(val);
        }

        let in_ptrs: Vec<*const c_char> = c_names.iter().map(|c| c.as_ptr()).collect();
        let in_val_ptrs: Vec<*const c_void> = ort_inputs.iter().map(|&p| p as *const c_void).collect();
        let out_ptrs: Vec<*const c_char> = session.output_names.iter().map(|c| c.as_ptr()).collect();
        let mut ort_outputs: Vec<*mut c_void> = vec![std::ptr::null_mut(); out_ptrs.len()];

        let st = run_fn(
            session.ptr,
            std::ptr::null(),
            in_ptrs.as_ptr(),
            in_val_ptrs.as_ptr(),
            in_ptrs.len(),
            out_ptrs.as_ptr(),
            out_ptrs.len(),
            ort_outputs.as_mut_ptr(),
        );
        for p in ort_inputs {
            rel_val(p);
        }

        if let Err(e) = ort.check(st) {
            for p in ort_outputs {
                if !p.is_null() { rel_val(p); }
            }
            return Err(e);
        }

        let mut results = Vec::with_capacity(ort_outputs.len());
        // Type code comes from index 60 GetTensorElementType; read it to preserve i64/bool state tensors.
        let get_elem_type: unsafe extern "system" fn(*const c_void, *mut i32) -> OrtStatusPtr =
            ort.fn_ptr(60);

        for out_val in ort_outputs {
            let mut tinfo: *mut c_void = std::ptr::null_mut();
            let mut extract_err = ort.check(get_tinfo(out_val, &mut tinfo));
            if extract_err.is_ok() {
                let (mut rank, mut count, mut elem_ty) = (0usize, 0usize, ORT_TYPE_FLOAT);
                extract_err = ort.check(get_dims_cnt(tinfo, &mut rank));
                let mut shape = vec![0i64; rank];
                if extract_err.is_ok() && rank > 0 {
                    extract_err = ort.check(get_dims(tinfo, shape.as_mut_ptr(), rank));
                }
                if extract_err.is_ok() {
                    extract_err = ort.check(get_elem_cnt(tinfo, &mut count));
                }
                if extract_err.is_ok() {
                    extract_err = ort.check(get_elem_type(tinfo, &mut elem_ty));
                }
                if extract_err.is_ok() {
                    let mut raw_ptr: *mut c_void = std::ptr::null_mut();
                    extract_err = ort.check(get_mut_data(out_val, &mut raw_ptr));
                    if extract_err.is_ok() {
                        let td = match elem_ty {
                            ORT_TYPE_INT64 => {
                                let slice = if count == 0 {
                                    &[]
                                } else {
                                    std::slice::from_raw_parts(raw_ptr as *const i64, count)
                                };
                                TensorData::I64 { shape, data: slice.to_vec() }
                            }
                            ORT_TYPE_BOOL => {
                                let slice = if count == 0 {
                                    &[]
                                } else {
                                    std::slice::from_raw_parts(raw_ptr as *const u8, count)
                                };
                                TensorData::Bool { shape, data: slice.to_vec() }
                            }
                            _ => {
                                let slice = if count == 0 {
                                    &[]
                                } else {
                                    std::slice::from_raw_parts(raw_ptr as *const f32, count)
                                };
                                TensorData::F32 { shape, data: slice.to_vec() }
                            }
                        };
                        results.push(td);
                    }
                }
                rel_tinfo(tinfo);
            }
            rel_val(out_val);
            extract_err?;
        }
        Ok(results)
    }
}

// ── Unigram Tokenizer (loads HF `tokenizer.json`, zero external deps) ────────

pub struct UnigramTokenizer {
    vocab: HashMap<String, (usize, f32)>,
    max_piece_chars: usize,
}

impl UnigramTokenizer {
    pub fn from_file(path: &Path) -> Result<Self> {
        let txt = std::fs::read_to_string(path)
            .with_context(|| format!("Read tokenizer {}", path.display()))?;
        Self::from_json_str(&txt)
    }

    pub fn from_json_str(txt: &str) -> Result<Self> {
        let root: serde_json::Value = serde_json::from_str(txt)?;
        let arr = root
            .get("model")
            .and_then(|m| m.get("vocab"))
            .and_then(|v| v.as_array())
            .context("tokenizer.json missing model.vocab")?;
        let mut vocab = HashMap::with_capacity(arr.len());
        let mut max_chars = 1usize;
        for (idx, item) in arr.iter().enumerate() {
            if let Some(pair) = item.as_array() {
                let piece = pair.first().and_then(|v| v.as_str()).unwrap_or("");
                let score = pair.get(1).and_then(|v| v.as_f64()).unwrap_or(-10.0) as f32;
                max_chars = max_chars.max(piece.chars().count());
                vocab.insert(piece.to_string(), (idx, score));
            }
        }
        Ok(Self {
            vocab,
            max_piece_chars: max_chars.min(32),
        })
    }

    /// Encode UTF-8 text via SentencePiece Metaspace + Viterbi Unigram DP.
    pub fn encode(&self, text: &str) -> Vec<i64> {
        let norm = format!("\u{2581}{}", text.replace(' ', "\u{2581}"));
        let chars: Vec<(usize, char)> = norm.char_indices().collect();
        let n = chars.len();
        if n == 0 {
            return Vec::new();
        }
        let mut byte_bounds: Vec<usize> = chars.iter().map(|&(b, _)| b).collect();
        byte_bounds.push(norm.len());

        let mut best_score = vec![f32::NEG_INFINITY; n + 1];
        let mut best_prev = vec![0usize; n + 1];
        let mut best_id = vec![0i64; n + 1];
        best_score[0] = 0.0;

        for i in 0..n {
            if !best_score[i].is_finite() {
                continue;
            }
            let max_j = (i + self.max_piece_chars).min(n);
            for j in (i + 1)..=max_j {
                let sub = &norm[byte_bounds[i]..byte_bounds[j]];
                if let Some(&(id, sc)) = self.vocab.get(sub) {
                    let cand = best_score[i] + sc;
                    if cand > best_score[j] {
                        best_score[j] = cand;
                        best_prev[j] = i;
                        best_id[j] = id as i64;
                    }
                }
            }
            // Fallback for unknown character -> <unk> (id 0).
            if !best_score[i + 1].is_finite() {
                best_score[i + 1] = best_score[i] - 20.0;
                best_prev[i + 1] = i;
                best_id[i + 1] = 0;
            }
        }

        let mut ids = Vec::new();
        let mut cur = n;
        while cur > 0 {
            ids.push(best_id[cur]);
            cur = best_prev[cur];
        }
        ids.reverse();
        ids
    }
}

// ── Pure Rust Safetensors Parser (loads `eve.safetensors`) ───────────────────

#[derive(Debug, Clone)]
enum SfTensor {
    F32 { shape: Vec<usize>, data: Vec<f32> },
    I64 { #[allow(dead_code)] shape: Vec<usize>, data: Vec<i64> },
}

fn bf16_to_f32(b: [u8; 2]) -> f32 {
    let bits = u16::from_le_bytes(b);
    f32::from_bits((bits as u32) << 16)
}

fn load_safetensors(path: &Path) -> Result<HashMap<String, SfTensor>> {
    let bytes = std::fs::read(path).with_context(|| format!("Read {}", path.display()))?;
    anyhow::ensure!(bytes.len() > 8, "Truncated safetensors file");
    let hdr_len = u64::from_le_bytes(bytes[..8].try_into()?) as usize;
    let payload_start = 8 + hdr_len;
    anyhow::ensure!(bytes.len() >= payload_start, "Invalid safetensors header len");

    let hdr: serde_json::Value = serde_json::from_slice(&bytes[8..payload_start])?;
    let payload = &bytes[payload_start..];
    let obj = hdr.as_object().context("Invalid safetensors JSON header")?;

    let mut map = HashMap::new();
    for (key, meta) in obj {
        if key == "__metadata__" {
            continue;
        }
        let dtype = meta.get("dtype").and_then(|v| v.as_str()).unwrap_or("");
        let shape: Vec<usize> = meta
            .get("shape")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_u64().map(|n| n as usize)).collect())
            .unwrap_or_default();
        let offs = meta
            .get("data_offsets")
            .and_then(|v| v.as_array())
            .context("missing data_offsets")?;
        let s = offs.first().and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let e = offs.get(1).and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let raw = &payload[s..e];

        match dtype {
            "F32" => {
                let data: Vec<f32> = raw
                    .chunks_exact(4)
                    .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
                    .collect();
                map.insert(key.clone(), SfTensor::F32 { shape, data });
            }
            "BF16" => {
                let data: Vec<f32> = raw
                    .chunks_exact(2)
                    .map(|c| bf16_to_f32(c.try_into().unwrap()))
                    .collect();
                map.insert(key.clone(), SfTensor::F32 { shape, data });
            }
            "I64" => {
                let data: Vec<i64> = raw
                    .chunks_exact(8)
                    .map(|c| i64::from_le_bytes(c.try_into().unwrap()))
                    .collect();
                map.insert(key.clone(), SfTensor::I64 { shape, data });
            }
            other => {
                warn!("Skipping unsupported safetensors dtype {} for {}", other, key);
            }
        }
    }
    Ok(map)
}

// ── State Manifest & Pocket TTS Model Graph ──────────────────────────────────

#[derive(Clone, serde::Deserialize)]
struct ManifestEntry {
    index: usize,
    input_name: String,
    module: String,
    key: String,
    dtype: String,
    fill: String,
    shape: Vec<i64>,
}

struct PocketTtsRuntime {
    text_cond: OrtSessionWrap,
    flow_main: OrtSessionWrap,
    flow_flow: OrtSessionWrap,
    mimi_dec: OrtSessionWrap,
    tokenizer: UnigramTokenizer,
    flow_manifest: Vec<ManifestEntry>,
    mimi_manifest: Vec<ManifestEntry>,
    eve_state: HashMap<String, TensorData>,
    /// Speaker embedding this runtime was built with (`eve`, `anna`, ...).
    voice: String,
    /// MUST stay the last field. Rust drops struct fields in declaration
    /// order: the sessions above must be released BEFORE this value's `Drop`
    /// destroys the ONNX Runtime env/memory-info they were created from.
    /// With `ort` declared first, every unload (idle auto-offload, voice
    /// switch) released the env first and then called ReleaseSession on a
    /// destroyed env — an access violation that silently closed the app
    /// ~5 s after launch on Windows.
    ort: OrtBindings,
}

impl PocketTtsRuntime {
    fn load(voice: &str) -> Result<Self> {
        let model_dir = find_tts_model_dir()
            .context("Pocket TTS model weights are not installed yet.")?;
        let ort_path = find_onnxruntime_dylib()
            .context("ONNX Runtime shared library not found.")?;

        // Validate the voice embedding BEFORE touching ONNX Runtime: creating
        // the ORT env + four sessions touches ~125 MB of weights, and doing
        // that first meant a missing speaker file nearly doubled the startup
        // high-water mark just to fail on the next line.
        let voice_file = resolve_voice_file(&model_dir, voice).with_context(|| {
            format!("Pocket TTS voice '{voice}' is not downloaded yet")
        })?;
        let tensors = load_safetensors(&voice_file)?;

        let bundle_txt = std::fs::read_to_string(model_dir.join("bundle.json"))?;
        let bundle: serde_json::Value = serde_json::from_str(&bundle_txt)?;
        let flow_manifest: Vec<ManifestEntry> =
            serde_json::from_value(bundle["flow_lm_state_manifest"].clone())?;
        let mimi_manifest: Vec<ManifestEntry> =
            serde_json::from_value(bundle["mimi_state_manifest"].clone())?;
        let tokenizer = UnigramTokenizer::from_file(&model_dir.join("tokenizer.json"))?;
        let eve_state = build_voice_state(&flow_manifest, &tensors);

        let ort = OrtBindings::load(&ort_path)?;
        let threads = num_cpus().clamp(2, 6) as i32;

        let t0 = std::time::Instant::now();
        let text_cond = ort.create_session(&model_dir.join("text_conditioner.onnx"), threads)?;
        let flow_main = ort.create_session(&model_dir.join("flow_lm_main_int8.onnx"), threads)?;
        let flow_flow = ort.create_session(&model_dir.join("flow_lm_flow_int8.onnx"), threads)?;
        let mimi_dec = ort.create_session(&model_dir.join("mimi_decoder_int8.onnx"), threads)?;

        info!(
            "Pocket TTS loaded cleanly (voice={voice}) in {} ms (threads={})",
            t0.elapsed().as_millis(),
            threads
        );

        Ok(Self {
            ort,
            text_cond,
            flow_main,
            flow_flow,
            mimi_dec,
            tokenizer,
            flow_manifest,
            mimi_manifest,
            eve_state,
            voice: voice.to_string(),
        })
    }

    fn synthesize(&self, raw_text: &str) -> Result<Vec<f32>> {
        let (prepared, eos_guess) = prepare_text_prompt(raw_text);
        if prepared.is_empty() {
            return Ok(Vec::new());
        }

        let token_ids = self.tokenizer.encode(&prepared);
        let tok_count = token_ids.len();
        let text_tensor = TensorData::I64 {
            shape: vec![1, tok_count as i64],
            data: token_ids,
        };
        let tc_out = run_ort(&self.ort, &self.text_cond, &[("token_ids", &text_tensor)])?;
        let mut temb = tc_out.into_iter().next().context("Empty text_conditioner output")?;
        if let TensorData::F32 { ref mut shape, .. } = temb {
            if shape.len() == 2 {
                shape.insert(0, 1);
            }
        }

        let mut flow_state = self.eve_state.clone();
        let empty_seq = TensorData::F32 {
            shape: vec![1, 0, LATENT_DIM as i64],
            data: Vec::new(),
        };
        let empty_text = TensorData::F32 {
            shape: vec![1, 0, COND_DIM as i64],
            data: Vec::new(),
        };

        // 1. Condition state on text embeddings.
        {
            let mut inputs: Vec<(&str, &TensorData)> = vec![
                ("sequence", &empty_seq),
                ("text_embeddings", &temb),
            ];
            for e in &self.flow_manifest {
                inputs.push((e.input_name.as_str(), &flow_state[&e.input_name]));
            }
            let res = run_ort(&self.ort, &self.flow_main, &inputs)?;
            for e in &self.flow_manifest {
                if let Some(val) = res.get(2 + e.index) {
                    flow_state.insert(e.input_name.clone(), val.clone());
                }
            }
        }

        // 2. Autoregressive flow-matching latent generation.
        let est_secs = (tok_count as f32) / 3.0 + 2.0;
        let max_frames = ((est_secs * 12.5).ceil() as usize).clamp(16, 200);
        let frames_after_eos = eos_guess + 2;

        let mut curr = TensorData::F32 {
            shape: vec![1, 1, LATENT_DIM as i64],
            data: vec![f32::NAN; LATENT_DIM],
        };
        let s_zero = TensorData::F32 {
            shape: vec![1, 1],
            data: vec![0.0],
        };
        let t_one = TensorData::F32 {
            shape: vec![1, 1],
            data: vec![1.0],
        };

        let mut prng = FastGaussian::from_clock();
        let mut latents_flat: Vec<f32> = Vec::new();
        let mut frame_count = 0usize;
        let mut eos_step: Option<usize> = None;
        let noise_std = TEMP.sqrt();

        for step in 0..max_frames {
            let cond_out = {
                let mut inputs: Vec<(&str, &TensorData)> = vec![
                    ("sequence", &curr),
                    ("text_embeddings", &empty_text),
                ];
                for e in &self.flow_manifest {
                    inputs.push((e.input_name.as_str(), &flow_state[&e.input_name]));
                }
                run_ort(&self.ort, &self.flow_main, &inputs)?
            };

            let cond = &cond_out[0];
            let eos_logit = match &cond_out[1] {
                TensorData::F32 { data, .. } => *data.first().unwrap_or(&-10.0),
                _ => -10.0,
            };
            for e in &self.flow_manifest {
                if let Some(val) = cond_out.get(2 + e.index) {
                    flow_state.insert(e.input_name.clone(), val.clone());
                }
            }

            if eos_logit > -4.0 && eos_step.is_none() {
                eos_step = Some(step);
            }
            if let Some(es) = eos_step {
                if step >= es + frames_after_eos {
                    break;
                }
            }

            let noise: Vec<f32> = (0..LATENT_DIM).map(|_| prng.next_gaussian(noise_std)).collect();
            let x_tensor = TensorData::F32 {
                shape: vec![1, LATENT_DIM as i64],
                data: noise.clone(),
            };
            let flow_out = run_ort(
                &self.ort,
                &self.flow_flow,
                &[
                    ("c", cond),
                    ("s", &s_zero),
                    ("t", &t_one),
                    ("x", &x_tensor),
                ],
            )?;
            let flow_vec = match &flow_out[0] {
                TensorData::F32 { data, .. } => data,
                _ => anyhow::bail!("Unexpected flow output dtype"),
            };
            let next_latent: Vec<f32> = noise
                .iter()
                .zip(flow_vec.iter())
                .map(|(n, f)| n + f)
                .collect();
            latents_flat.extend_from_slice(&next_latent);
            frame_count += 1;
            curr = TensorData::F32 {
                shape: vec![1, 1, LATENT_DIM as i64],
                data: next_latent,
            };
        }

        if frame_count == 0 {
            return Ok(Vec::new());
        }

        // 3. Mimi neural audio decoding in 15-frame chunks.
        let mut mimi_state: HashMap<String, TensorData> = self
            .mimi_manifest
            .iter()
            .map(|e| {
                (
                    e.input_name.clone(),
                    TensorData::zeros(&e.shape, &e.dtype, &e.fill),
                )
            })
            .collect();

        let mut pcm_out: Vec<f32> = Vec::with_capacity(frame_count * 1920);
        let chunk_frames = 15usize;
        let mut start = 0usize;
        while start < frame_count {
            let end = (start + chunk_frames).min(frame_count);
            let slice_len = end - start;
            let chunk_tensor = TensorData::F32 {
                shape: vec![1, slice_len as i64, LATENT_DIM as i64],
                data: latents_flat[start * LATENT_DIM..end * LATENT_DIM].to_vec(),
            };
            let res = {
                let mut inputs: Vec<(&str, &TensorData)> = vec![("latent", &chunk_tensor)];
                for e in &self.mimi_manifest {
                    inputs.push((e.input_name.as_str(), &mimi_state[&e.input_name]));
                }
                run_ort(&self.ort, &self.mimi_dec, &inputs)?
            };
            if let Some(TensorData::F32 { data, .. }) = res.first() {
                pcm_out.extend(data.iter().map(|s| s.clamp(-1.0, 1.0)));
            }
            for e in &self.mimi_manifest {
                if let Some(val) = res.get(1 + e.index) {
                    mimi_state.insert(e.input_name.clone(), val.clone());
                }
            }
            start = end;
        }

        Ok(pcm_out)
    }
}

fn build_voice_state(
    manifest: &[ManifestEntry],
    sf_tensors: &HashMap<String, SfTensor>,
) -> HashMap<String, TensorData> {
    let mut state = HashMap::new();
    for entry in manifest {
        let mut target = TensorData::zeros(&entry.shape, &entry.dtype, &entry.fill);
        let key = format!("{}/{}", entry.module, entry.key);
        let found = sf_tensors.get(&key).cloned().or_else(|| {
            if entry.key == "step" {
                let off_key = format!("{}/offset", entry.module);
                if let Some(SfTensor::I64 { data, .. }) = sf_tensors.get(&off_key) {
                    return Some(SfTensor::I64 {
                        shape: vec![1],
                        data: vec![*data.first().unwrap_or(&0)],
                    });
                }
            }
            None
        });

        if let Some(src) = found {
            match (&mut target, src) {
                (
                    TensorData::F32 { shape: dst_shape, data: dst },
                    SfTensor::F32 { shape: src_shape, data: src_data },
                ) if dst_shape.len() == src_shape.len() => {
                    copy_prefix_nd_f32(&src_data, &src_shape, dst, dst_shape);
                }
                (
                    TensorData::I64 { data: dst, .. },
                    SfTensor::I64 { data: src_data, .. },
                ) => {
                    let n = dst.len().min(src_data.len());
                    dst[..n].copy_from_slice(&src_data[..n]);
                }
                _ => {}
            }
        }
        state.insert(entry.input_name.clone(), target);
    }
    state
}

fn copy_prefix_nd_f32(src: &[f32], src_shape: &[usize], dst: &mut [f32], dst_shape: &[i64]) {
    if src_shape.is_empty() {
        if !src.is_empty() && !dst.is_empty() {
            dst[0] = src[0];
        }
        return;
    }
    let rank = src_shape.len();
    let bounds: Vec<usize> = (0..rank)
        .map(|i| src_shape[i].min(dst_shape[i].max(0) as usize))
        .collect();
    if bounds.contains(&0) {
        return;
    }
    let mut src_strides = vec![1usize; rank];
    let mut dst_strides = vec![1usize; rank];
    for i in (0..rank - 1).rev() {
        src_strides[i] = src_strides[i + 1] * src_shape[i + 1];
        dst_strides[i] = dst_strides[i + 1] * (dst_shape[i + 1].max(0) as usize);
    }
    let inner_len = bounds[rank - 1];
    let outer_count: usize = bounds[..rank - 1].iter().product();
    let mut idx = vec![0usize; rank.saturating_sub(1)];
    for _ in 0..outer_count {
        let mut s_off = 0usize;
        let mut d_off = 0usize;
        for d in 0..idx.len() {
            s_off += idx[d] * src_strides[d];
            d_off += idx[d] * dst_strides[d];
        }
        dst[d_off..d_off + inner_len].copy_from_slice(&src[s_off..s_off + inner_len]);
        for d in (0..idx.len()).rev() {
            idx[d] += 1;
            if idx[d] < bounds[d] {
                break;
            }
            idx[d] = 0;
        }
    }
}

/// Match `PocketTTSOnnx._prepare_text_prompt` normalization rules.
pub fn prepare_text_prompt(raw: &str) -> (String, usize) {
    let mut text = raw.trim().replace(['\n', '\r'], " ");
    while text.contains("  ") {
        text = text.replace("  ", " ");
    }
    if text.is_empty() {
        return (String::new(), 1);
    }
    text = text.replace(';', ",");
    let words = text.split_whitespace().count();
    let guess = if words <= 4 { 3 } else { 1 };
    let mut chars = text.chars();
    if let Some(first) = chars.next() {
        if first.is_lowercase() {
            text = format!("{}{}", first.to_uppercase(), chars.as_str());
        }
    }
    if text.chars().last().map(|c| c.is_alphanumeric()).unwrap_or(false) {
        text.push('.');
    }
    if words <= 5 {
        text = format!("        {}", text);
    }
    (text, guess)
}

struct FastGaussian {
    state: u64,
    spare: Option<f32>,
}

impl FastGaussian {
    fn from_clock() -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        Self {
            state: seed ^ 0x9E37_79B9_7F4A_7C15,
            spare: None,
        }
    }

    fn next_u01(&mut self) -> f32 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        ((x >> 40) as f32 / ((1u32 << 24) as f32)).max(1e-7)
    }

    fn next_gaussian(&mut self, std_dev: f32) -> f32 {
        if let Some(v) = self.spare.take() {
            return v * std_dev;
        }
        let u1 = self.next_u01();
        let u2 = self.next_u01();
        let mag = (-2.0 * u1.ln()).sqrt();
        let z0 = mag * (2.0 * std::f32::consts::PI * u2).cos();
        let z1 = mag * (2.0 * std::f32::consts::PI * u2).sin();
        self.spare = Some(z1);
        z0 * std_dev
    }
}

// ── Public TTS Engine ────────────────────────────────────────────────────────

pub struct TtsEngine {
    runtime: Mutex<Option<PocketTtsRuntime>>,
    busy_dl: Arc<Mutex<bool>>,
    /// Speaker selected in the dashboard ("eve", "anna", ...).
    voice: Mutex<String>,
    /// Number of synthesize+playback calls currently in flight. The idle
    /// offload timer must not unload ORT sessions while a reply is speaking.
    active: AtomicUsize,
    /// Monotonic activity counter (bumped on speak start + finish) so the UI
    /// poll can restart the idle-offload countdown after a TTS-only reply
    /// even when no dictation turn happened.
    activity: AtomicU64,
}

struct TtsBusyGuard<'a>(&'a TtsEngine);
impl Drop for TtsBusyGuard<'_> {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, AtomicOrdering::AcqRel);
        self.0.activity.fetch_add(1, AtomicOrdering::AcqRel);
    }
}

impl TtsEngine {
    pub fn global() -> &'static Self {
        static TTS: OnceLock<TtsEngine> = OnceLock::new();
        TTS.get_or_init(|| Self {
            runtime: Mutex::new(None),
            busy_dl: Arc::new(Mutex::new(false)),
            voice: Mutex::new(DEFAULT_TTS_VOICE.to_string()),
            active: AtomicUsize::new(0),
            activity: AtomicU64::new(0),
        })
    }

    /// True while a synthesis/playback call is in flight.
    pub fn is_busy(&self) -> bool {
        self.active.load(AtomicOrdering::Acquire) > 0
    }

    /// Monotonic activity counter for the idle-offload timer.
    pub fn activity_seq(&self) -> u64 {
        self.activity.load(AtomicOrdering::Acquire)
    }

    /// True if the Pocket TTS *engine* (ONNX graph + ONNX Runtime) is ready.
    /// The voice is a separate, small download (`voice_ready`).
    pub fn assets_present() -> bool {
        find_tts_model_dir().is_some() && find_onnxruntime_dylib().is_some()
    }

    /// Set the active speaker. Drops a resident runtime built for a different
    /// voice so the next reply loads the newly selected one (same on-demand /
    /// offload lifecycle as every other engine).
    pub fn set_voice(&self, voice: &str) {
        let v = if TTS_VOICES.contains(&voice) {
            voice
        } else {
            DEFAULT_TTS_VOICE
        };
        let changed = self
            .voice
            .lock()
            .map(|mut g| {
                if g.as_str() == v {
                    false
                } else {
                    *g = v.to_string();
                    true
                }
            })
            .unwrap_or(false);
        if changed {
            self.unload();
        }
    }

    pub fn selected_voice(&self) -> String {
        self.voice
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| DEFAULT_TTS_VOICE.to_string())
    }

    /// True when the selected voice's embedding is on disk.
    pub fn voice_ready(&self) -> bool {
        voice_present(&self.selected_voice())
    }

    /// Download the Pocket TTS English 2026-04 INT8 ONNX engine (~125 MB)
    /// plus the ONNX Runtime shared library if missing. Voices are separate.
    pub fn download_assets<F>(mut on_progress: F) -> Result<()>
    where
        F: FnMut(&str, u8),
    {
        let dir = tts_dir();
        std::fs::create_dir_all(&dir)?;

        // Approximate file weights so the bar advances smoothly by bytes
        // instead of jumping once per file.
        let items: &[(&str, &str, u64)] = &[
            ("bundle.json", "Downloading Pocket TTS config...", 24),
            ("tokenizer.json", "Downloading Pocket TTS tokenizer...", 239),
            ("text_conditioner.onnx", "Downloading text conditioner...", 16_004),
            ("flow_lm_flow_int8.onnx", "Downloading flow module...", 9_729),
            ("mimi_decoder_int8.onnx", "Downloading Mimi codec...", 22_152),
            ("flow_lm_main_int8.onnx", "Downloading Pocket TTS core...", 74_552),
        ];
        let total_kb: u64 = items.iter().map(|(_, _, kb)| *kb).sum::<u64>().max(1);
        let mut done_kb: u64 = 0;

        for (fname, label, kb) in items.iter() {
            let dest = dir.join(fname);
            if dest.exists()
                && std::fs::metadata(&dest)
                    .map(|m| m.len() > 200)
                    .unwrap_or(false)
            {
                done_kb += *kb;
                continue;
            }
            let url = match *fname {
                "tokenizer.json" => format!("{}/tokenizer.json", KYUTAI_BASE_URL),
                other => format!("{}/{}", ONNX_BASE_URL, other),
            };
            on_progress(label, pct_of(done_kb, total_kb, 0, 85));
            let base = done_kb;
            let kb_this = *kb;
            fetch::fetch_to_file(&url, &dest, |received, total| {
                let frac = if total > 0 {
                    (received as f64 / total as f64).clamp(0.0, 1.0)
                } else {
                    0.5
                };
                let pct = pct_of(base, total_kb, (frac * kb_this as f64) as u64, 85);
                on_progress(label, pct);
            })?;
            done_kb += *kb;
        }

        if find_onnxruntime_dylib().is_none() {
            on_progress("Downloading ONNX Runtime library...", 88);
            download_onnxruntime_into(&dir)?;
        }

        on_progress("Pocket TTS engine ready - now pick a voice", 100);
        Ok(())
    }

    /// Download one speaker embedding (~4-8 MB) into `voices/<id>.safetensors`.
    pub fn download_voice<F>(voice: &str, mut on_progress: F) -> Result<()>
    where
        F: FnMut(&str, u8),
    {
        if !TTS_VOICES.contains(&voice) {
            anyhow::bail!("Unknown Pocket TTS voice '{voice}'");
        }
        if voice_present(voice) {
            on_progress(&format!("{} voice ready", voice_label(voice)), 100);
            return Ok(());
        }
        let dest = tts_dir().join("voices").join(format!("{voice}.safetensors"));
        let url = format!("{}/embeddings/{voice}.safetensors", KYUTAI_BASE_URL);
        let label = format!("Downloading {} voice...", voice_label(voice));
        on_progress(&label, 1);
        fetch::fetch_to_file(&url, &dest, |received, total| {
            let pct = if total > 0 {
                ((received as f64 / total as f64) * 100.0).clamp(1.0, 100.0) as u8
            } else {
                30
            };
            on_progress(&label, pct);
        })?;
        on_progress(&format!("{} voice ready", voice_label(voice)), 100);
        Ok(())
    }

    /// Release resident Pocket TTS sessions to free RAM (auto-offload).
    pub fn unload(&self) {
        if let Ok(mut g) = self.runtime.lock() {
            if g.take().is_some() {
                info!("Pocket TTS unloaded (auto-offload)");
            }
        }
    }

    /// Mark a TTS download worker active/inactive (read by the dashboard
    /// guard and the poll loop).
    pub fn set_downloading(&self, active: bool) {
        if let Ok(mut b) = self.busy_dl.lock() {
            *b = active;
        }
    }

    /// Pre-load Pocket TTS ONNX sessions + the selected voice so the first
    /// reply is instant (same on-demand load as the STT engines). Refuses
    /// early — before any ORT/session allocation — when the voice is missing.
    pub fn ensure_loaded(&self) -> Result<()> {
        let voice = self.selected_voice();
        if !voice_present(&voice) {
            anyhow::bail!("Pocket TTS voice '{voice}' is not downloaded yet");
        }
        let mut g = self
            .runtime
            .lock()
            .map_err(|_| anyhow::anyhow!("TTS lock poisoned"))?;
        let stale = g.as_ref().map(|r| r.voice != voice).unwrap_or(true);
        if stale {
            *g = Some(PocketTtsRuntime::load(&voice)?);
        }
        Ok(())
    }

    /// Synthesize text into 24 kHz mono f32 PCM samples with the selected voice.
    pub fn synthesize_to_pcm(&self, text: &str) -> Result<Vec<f32>> {
        let voice = self.selected_voice();
        if !voice_present(&voice) {
            anyhow::bail!("Pocket TTS voice '{voice}' is not downloaded yet");
        }
        let mut g = self
            .runtime
            .lock()
            .map_err(|_| anyhow::anyhow!("TTS lock poisoned"))?;
        let stale = g.as_ref().map(|r| r.voice != voice).unwrap_or(true);
        if stale {
            *g = Some(PocketTtsRuntime::load(&voice)?);
        }
        let rt = g.as_ref().context("Pocket TTS runtime unavailable")?;
        let t0 = std::time::Instant::now();
        let pcm = rt.synthesize(text)?;
        info!(
            "Pocket TTS ({voice}) synthesized {:.2}s audio in {} ms",
            pcm.len() as f32 / SAMPLE_RATE as f32,
            t0.elapsed().as_millis()
        );
        Ok(pcm)
    }

    /// Synthesize text directly to a 24 kHz mono 16-bit WAV file.
    pub fn synthesize_to_wav(&self, text: &str, path: &Path) -> Result<()> {
        let pcm = self.synthesize_to_pcm(text)?;
        save_wav_f32(&pcm, path)
    }

    /// Speak `text` synchronously: Pocket TTS (Eve) via `cpal`, with OS fallback
    /// only if Pocket TTS weights are not downloaded yet.
    pub fn speak_sync(&self, text: &str) -> Result<()> {
        if text.trim().is_empty() {
            return Ok(());
        }
        self.active.fetch_add(1, AtomicOrdering::AcqRel);
        self.activity.fetch_add(1, AtomicOrdering::AcqRel);
        let _busy = TtsBusyGuard(self);
        if Self::assets_present() && self.voice_ready() {
            match self.synthesize_to_pcm(text) {
                Ok(pcm) => {
                    if let Err(e) = play_pcm_to_default_speaker(&pcm, SAMPLE_RATE) {
                        warn!("cpal playback failed ({}), trying platform fallback", e);
                        speak_platform(text)?;
                    }
                    return Ok(());
                }
                Err(e) => {
                    warn!("Pocket TTS synthesis error ({}), falling back to OS TTS", e);
                }
            }
        } else if !Self::assets_present() {
            info!("Pocket TTS weights not yet downloaded; using OS TTS fallback");
        } else {
            info!(
                "Pocket TTS voice '{}' is not downloaded yet; using OS TTS fallback",
                self.selected_voice()
            );
        }
        speak_platform(text)
    }

    /// Speak `text` asynchronously on a dedicated background thread.
    pub fn speak(&self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        let msg = text.to_string();
        std::thread::Builder::new()
            .name("tts-speak".into())
            .spawn(move || {
                if let Err(e) = TtsEngine::global().speak_sync(&msg) {
                    warn!("TTS speak failed: {}", e);
                }
            })
            .ok();
    }

    pub fn is_downloading(&self) -> bool {
        self.busy_dl.lock().map(|b| *b).unwrap_or(false)
    }
}

/// Write 24 kHz mono float samples as standard 16-bit PCM WAV.
pub fn save_wav_f32(pcm: &[f32], path: &Path) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec)?;
    for &s in pcm {
        let q = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        writer.write_sample(q)?;
    }
    writer.finalize()?;
    Ok(())
}

#[cfg(feature = "audio-capture")]
fn play_pcm_to_default_speaker(pcm: &[f32], src_rate: u32) -> Result<()> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    if pcm.is_empty() {
        return Ok(());
    }
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .context("No default speaker device")?;
    let cfg = device.default_output_config()?;
    let dst_rate = cfg.sample_rate().0;
    let channels = cfg.channels().max(1) as usize;

    // Linear resample to output device sample rate.
    let resampled: Vec<f32> = if dst_rate == src_rate {
        pcm.to_vec()
    } else {
        let out_len = ((pcm.len() as u64 * dst_rate as u64) / src_rate as u64).max(1) as usize;
        let mut buf = Vec::with_capacity(out_len);
        for i in 0..out_len {
            let src_pos = (i as f64) * (src_rate as f64) / (dst_rate as f64);
            let i0 = (src_pos.floor() as usize).min(pcm.len() - 1);
            let i1 = (i0 + 1).min(pcm.len() - 1);
            let frac = (src_pos - i0 as f64) as f32;
            buf.push(pcm[i0] * (1.0 - frac) + pcm[i1] * frac);
        }
        buf
    };

    let data = Arc::new(resampled);
    let cursor = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let data_c = Arc::clone(&data);
    let cursor_c = Arc::clone(&cursor);
    let done_c = Arc::clone(&done);

    let stream = device.build_output_stream(
        &cfg.config(),
        move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
            for frame in out.chunks_mut(channels) {
                let idx = cursor_c.fetch_add(1, Ordering::Relaxed);
                let sample = data_c.get(idx).copied().unwrap_or(0.0);
                for ch in frame {
                    *ch = sample;
                }
                if idx >= data_c.len() {
                    done_c.store(true, Ordering::Release);
                }
            }
        },
        |err| warn!("cpal output stream error: {}", err),
        None,
    )?;
    stream.play()?;

    let dur_ms = ((data.len() as u64 * 1000) / dst_rate.max(1) as u64) + 120;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(dur_ms + 3000);
    while !done.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    std::thread::sleep(std::time::Duration::from_millis(80));
    drop(stream);
    Ok(())
}

#[cfg(not(feature = "audio-capture"))]
fn play_pcm_to_default_speaker(_pcm: &[f32], _src_rate: u32) -> Result<()> {
    anyhow::bail!("audio-capture feature not enabled")
}

// ── Fallback Platform TTS (used only before Pocket TTS assets arrive) ────────

#[cfg(target_os = "windows")]
fn speak_platform(text: &str) -> Result<()> {
    use std::os::windows::process::CommandExt;
    let escaped = text.replace('\'', "''");
    let script = format!(
        "Add-Type -AssemblyName System.Speech; \
         $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
         $s.Speak('{}')",
        escaped
    );
    let st = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(0x08000000)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    if !st.success() {
        anyhow::bail!("Windows SAPI exited with {}", st);
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn speak_platform(text: &str) -> Result<()> {
    for bin in &["espeak-ng", "espeak", "spd-say"] {
        if let Ok(st) = std::process::Command::new(bin)
            .arg(text)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
        {
            if st.success() {
                return Ok(());
            }
        }
    }
    anyhow::bail!("Pocket TTS is not installed yet and no espeak fallback is available")
}

// ── Asset Discovery & Provisioning ───────────────────────────────────────────

const REQUIRED_TTS_FILES: &[&str] = &[
    "bundle.json",
    "tokenizer.json",
    "text_conditioner.onnx",
    "flow_lm_main_int8.onnx",
    "flow_lm_flow_int8.onnx",
    "mimi_decoder_int8.onnx",
];

fn has_all_files(dir: &Path) -> bool {
    dir.exists()
        && REQUIRED_TTS_FILES.iter().all(|f| {
            let p = dir.join(f);
            p.exists() && std::fs::metadata(&p).map(|m| m.len() > 200).unwrap_or(false)
        })
}

pub fn find_tts_model_dir() -> Option<PathBuf> {
    let candidates = [
        tts_dir(),
        std::env::temp_dir().join("pocket_tts_verify"),
    ];
    candidates.into_iter().find(|d| has_all_files(d))
}

/// Voice embedding for `voice` inside `dir`, or `None` when not downloaded.
/// Accepts the legacy flat `eve.safetensors` layout as well as `voices/`.
pub fn resolve_voice_file(dir: &Path, voice: &str) -> Option<PathBuf> {
    let candidates = [
        dir.join("voices").join(format!("{voice}.safetensors")),
        dir.join(format!("{voice}.safetensors")),
    ];
    candidates.into_iter().find(|p| {
        p.exists() && std::fs::metadata(p).map(|m| m.len() > 200).unwrap_or(false)
    })
}

/// True when the voice embedding is installed (engine dir or the legacy
/// verification fixture).
pub fn voice_present(voice: &str) -> bool {
    find_tts_model_dir()
        .map(|d| resolve_voice_file(&d, voice).is_some())
        .unwrap_or(false)
        || resolve_voice_file(&std::env::temp_dir().join("pocket_tts_verify"), voice).is_some()
}

/// Every voice that is downloaded on this device (in catalog order).
pub fn installed_voices() -> Vec<String> {
    TTS_VOICES
        .iter()
        .filter(|v| voice_present(v))
        .map(|v| v.to_string())
        .collect()
}

/// Map `done + partial` file weights onto `0..=hi` percent.
fn pct_of(done_kb: u64, total_kb: u64, partial_kb: u64, hi: u8) -> u8 {
    let pct = (((done_kb + partial_kb) as f64 / total_kb as f64) * hi as f64).round();
    pct.clamp(0.0, hi as f64) as u8
}

pub fn find_onnxruntime_dylib() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    let models_root = crate::models::catalog::models_root();

    #[cfg(target_os = "windows")]
    {
        candidates.push(tts_dir().join("onnxruntime.dll"));
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("tools/nemotron/onnxruntime.dll"));
                candidates.push(dir.join("onnxruntime.dll"));
                if let Some(ws) = dir.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
                    candidates.push(ws.join("tools/nemotron/onnxruntime.dll"));
                }
            }
        }
        candidates.push(models_root.join("runtimes/parakeet/onnxruntime.dll"));
    }

    #[cfg(target_os = "macos")]
    {
        candidates.push(tts_dir().join("libonnxruntime.dylib"));
        candidates.push(models_root.join("runtimes/parakeet/libonnxruntime.dylib"));
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("libonnxruntime.dylib"));
            }
        }
    }

    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        candidates.push(tts_dir().join("libonnxruntime.so"));
        candidates.push(models_root.join("runtimes/parakeet/libonnxruntime.so"));
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("tools/parakeet/libonnxruntime.so"));
                candidates.push(dir.join("libonnxruntime.so"));
            }
        }
        candidates.push(PathBuf::from("/usr/lib/quickstt/tools/parakeet/libonnxruntime.so"));
        candidates.push(PathBuf::from("/usr/lib/libonnxruntime.so"));
    }

    candidates.into_iter().find(|p| p.exists())
}

fn ort_lib_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "onnxruntime.dll"
    } else if cfg!(target_os = "macos") {
        "libonnxruntime.dylib"
    } else {
        "libonnxruntime.so"
    }
}

/// Pick the real shared library inside an ORT archive (not headers, not the
/// static `.a`, not symlink stubs).
fn is_ort_member(name: &str, size: u64) -> bool {
    let file = name.rsplit('/').next().unwrap_or(name);
    if file == ort_lib_name() {
        return size > 1024;
    }
    if file.starts_with("libonnxruntime.so.") {
        return size > 1024 * 1024;
    }
    if file.starts_with("libonnxruntime.") && file.ends_with(".dylib") {
        return size > 1024 * 1024;
    }
    if file == "onnxruntime.dll" {
        return size > 1024 * 1024;
    }
    false
}

/// Fetch + extract the ONNX Runtime shared library for THIS platform.
///
/// The URLs point at the `csukuangfj/onnxruntime-libs` mirror: the upstream
/// `microsoft/onnxruntime` download URLs the old code used are gone (HTTP
/// 404 on every OS, which is exactly why Pocket TTS never finished on Linux
/// Mint). The Linux builds are glibc 2.17, so one download works on any
/// distro; Windows x64/ARM64 archives contain the official DLL.
fn download_onnxruntime_into(dir: &Path) -> Result<()> {
    let target = ort_lib_name();
    let dest = dir.join(target);
    if dest.exists() {
        return Ok(());
    }
    let mut last_err: Option<String> = None;
    for name in onnxruntime_archives() {
        let url = format!("{ONNXRUNTIME_BASE}/{ONNXRUNTIME_TAG}/{name}");
        let archive = dir.join(name);
        if let Err(e) = fetch::fetch_to_file(&url, &archive, |_, _| {}) {
            last_err = Some(format!("{name}: {e}"));
            continue;
        }
        let extracted = if name.ends_with(".zip") {
            fetch::extract_from_zip(&archive, &dest, is_ort_member)
        } else {
            fetch::extract_from_tar_bz2(&archive, &dest, is_ort_member)
        };
        let _ = std::fs::remove_file(&archive);
        match extracted {
            Ok(n) if n > 0 => {
                info!("Installed ONNX Runtime {} ({} bytes) from {}", target, n, name);
                return Ok(());
            }
            Ok(_) => last_err = Some(format!("{name}: no {target} in archive")),
            Err(e) => last_err = Some(format!("{name}: {e}")),
        }
    }
    anyhow::bail!(
        "Could not install the ONNX Runtime library ({target}): {}",
        last_err.unwrap_or_else(|| "no download source available".into())
    )
}

fn num_cpus() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_prompt_normalization() {
        let (p, g) = prepare_text_prompt("brightness set to 50 percent");
        assert!(p.starts_with("        "));
        assert!(p.contains("Brightness set to 50 percent."));
        assert_eq!(g, 1);

        let (p2, g2) = prepare_text_prompt("done");
        assert!(p2.ends_with("Done."));
        assert_eq!(g2, 3);
    }

    #[test]
    fn unigram_tokenizer_and_eve_if_present() {
        let dir = match find_tts_model_dir() {
            Some(d) => d,
            None => return, // skipped when weights absent in offline CI
        };
        let tok = UnigramTokenizer::from_file(&dir.join("tokenizer.json")).unwrap();
        let ids = tok.encode("Brightness set to 50 percent.");
        assert_eq!(ids, vec![544, 2776, 472, 726, 266, 260, 437, 316, 324, 1719, 263]);

        // The engine weights can be downloaded while the separate voice
        // embedding is not; skip the voice assertion in that state.
        let Some(voice_file) = resolve_voice_file(&dir, "eve") else {
            return;
        };
        let sf = load_safetensors(&voice_file).unwrap();
        assert!(sf.contains_key("transformer.layers.0.self_attn/cache"));
    }

    #[test]
    fn synthesize_eve_live_if_present() {
        if !TtsEngine::assets_present() || !TtsEngine::global().voice_ready() {
            return;
        }
        let pcm = TtsEngine::global()
            .synthesize_to_pcm("Brightness set to fifty percent.")
            .expect("Pocket TTS Eve synthesis should succeed");
        assert!(pcm.len() > 12_000, "expected >0.5s audio, got {} samples", pcm.len());
        let peak = pcm.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(peak > 0.05, "audio appears silent: peak={}", peak);
        let out_wav = std::env::temp_dir().join("quickstt_rust_eve_test.wav");
        save_wav_f32(&pcm, &out_wav).unwrap();
        assert!(std::fs::metadata(&out_wav).unwrap().len() > 24_000);
        let _ = std::fs::remove_file(&out_wav);
    }
}
