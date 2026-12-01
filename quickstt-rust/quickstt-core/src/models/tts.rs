//! Kyutai Pocket TTS text-to-speech engine (default voice: Eve).
//!
//! Runs the official Pocket TTS English 2026-04 INT8 ONNX pipeline
//! (`text_conditioner.onnx`, `flow_lm_main_int8.onnx`, `flow_lm_flow_int8.onnx`,
//! `mimi_decoder_int8.onnx`) with Eve's precomputed transformer state
//! (`embeddings/eve.safetensors`) natively in Rust via Microsoft ONNX Runtime
//! dynamic C FFI (`libloading`, isolated from `ort-tract` wakeword globals) and
//! outputs 24 kHz mono audio directly to speakers via `cpal`.

use anyhow::{Context, Result};
use libloading::Library;
use std::collections::HashMap;
use std::ffi::{c_void, CStr, CString};
use std::io::{Read, Write};
use std::os::raw::c_char;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tracing::{info, warn};

const ONNX_BASE_URL: &str =
    "https://huggingface.co/KevinAHM/pocket-tts-onnx/resolve/main/onnx/english_2026-04";
const KYUTAI_BASE_URL: &str =
    "https://huggingface.co/kyutai/pocket-tts-without-voice-cloning/resolve/main/languages/english_2026-04";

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
    ort: OrtBindings,
    text_cond: OrtSessionWrap,
    flow_main: OrtSessionWrap,
    flow_flow: OrtSessionWrap,
    mimi_dec: OrtSessionWrap,
    tokenizer: UnigramTokenizer,
    flow_manifest: Vec<ManifestEntry>,
    mimi_manifest: Vec<ManifestEntry>,
    eve_state: HashMap<String, TensorData>,
}

impl PocketTtsRuntime {
    fn load() -> Result<Self> {
        let model_dir = find_tts_model_dir()
            .context("Pocket TTS model weights are not installed yet.")?;
        let ort_path = find_onnxruntime_dylib()
            .context("ONNX Runtime shared library not found.")?;

        let ort = OrtBindings::load(&ort_path)?;
        let threads = num_cpus().clamp(2, 6) as i32;

        let t0 = std::time::Instant::now();
        let text_cond = ort.create_session(&model_dir.join("text_conditioner.onnx"), threads)?;
        let flow_main = ort.create_session(&model_dir.join("flow_lm_main_int8.onnx"), threads)?;
        let flow_flow = ort.create_session(&model_dir.join("flow_lm_flow_int8.onnx"), threads)?;
        let mimi_dec = ort.create_session(&model_dir.join("mimi_decoder_int8.onnx"), threads)?;

        let bundle_txt = std::fs::read_to_string(model_dir.join("bundle.json"))?;
        let bundle: serde_json::Value = serde_json::from_str(&bundle_txt)?;
        let flow_manifest: Vec<ManifestEntry> =
            serde_json::from_value(bundle["flow_lm_state_manifest"].clone())?;
        let mimi_manifest: Vec<ManifestEntry> =
            serde_json::from_value(bundle["mimi_state_manifest"].clone())?;

        let tokenizer = UnigramTokenizer::from_file(&model_dir.join("tokenizer.json"))?;
        let eve_tensors = load_safetensors(&model_dir.join("eve.safetensors"))?;
        let eve_state = build_voice_state(&flow_manifest, &eve_tensors);

        info!(
            "Pocket TTS (Eve) loaded cleanly in {} ms (threads={})",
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
}

impl TtsEngine {
    pub fn global() -> &'static Self {
        static TTS: OnceLock<TtsEngine> = OnceLock::new();
        TTS.get_or_init(|| Self {
            runtime: Mutex::new(None),
            busy_dl: Arc::new(Mutex::new(false)),
        })
    }

    /// True if all Pocket TTS Eve files & ONNX Runtime shared lib are ready.
    pub fn assets_present() -> bool {
        find_tts_model_dir().is_some() && find_onnxruntime_dylib().is_some()
    }

    /// Download the Pocket TTS English 2026-04 INT8 ONNX bundle (~125 MB),
    /// Eve embeddings (6.5 MB), tokenizer.json, and ONNX Runtime if missing.
    pub fn download_assets<F>(mut on_progress: F) -> Result<()>
    where
        F: FnMut(&str, u8),
    {
        let dir = tts_dir();
        std::fs::create_dir_all(&dir)?;

        let items: &[(&str, &str)] = &[
            ("bundle.json", "Downloading Pocket TTS config…"),
            ("tokenizer.json", "Downloading Pocket TTS tokenizer…"),
            ("eve.safetensors", "Downloading Eve voice profile (6.5 MB)…"),
            ("text_conditioner.onnx", "Downloading text conditioner (16 MB)…"),
            ("flow_lm_flow_int8.onnx", "Downloading flow module (10 MB)…"),
            ("mimi_decoder_int8.onnx", "Downloading Mimi codec (23 MB)…"),
            ("flow_lm_main_int8.onnx", "Downloading Pocket TTS core (76 MB)…"),
        ];

        for (idx, (fname, label)) in items.iter().enumerate() {
            let dest = dir.join(fname);
            if dest.exists() && std::fs::metadata(&dest).map(|m| m.len() > 200).unwrap_or(false) {
                continue;
            }
            let pct = 5 + ((idx * 85) / items.len()) as u8;
            on_progress(label, pct);
            let url = match *fname {
                "tokenizer.json" => format!("{}/tokenizer.json", KYUTAI_BASE_URL),
                "eve.safetensors" => format!("{}/embeddings/eve.safetensors", KYUTAI_BASE_URL),
                other => format!("{}/{}", ONNX_BASE_URL, other),
            };
            download_to_file(&url, &dest)?;
        }

        if find_onnxruntime_dylib().is_none() {
            on_progress("Downloading ONNX Runtime library…", 92);
            download_onnxruntime_into(&dir)?;
        }

        on_progress("Pocket TTS (Eve) ready", 100);
        Ok(())
    }

    /// Release resident Pocket TTS sessions to free RAM.
    pub fn unload(&self) {
        if let Ok(mut g) = self.runtime.lock() {
            if g.take().is_some() {
                info!("Pocket TTS (Eve) unloaded");
            }
        }
    }

    /// Pre-load Pocket TTS ONNX sessions + Eve voice state so first reply is instant.
    pub fn ensure_loaded(&self) -> Result<()> {
        let mut g = self
            .runtime
            .lock()
            .map_err(|_| anyhow::anyhow!("TTS lock poisoned"))?;
        if g.is_none() {
            *g = Some(PocketTtsRuntime::load()?);
        }
        Ok(())
    }

    /// Synthesize text into 24 kHz mono f32 PCM samples using Kyutai Pocket TTS (Eve).
    pub fn synthesize_to_pcm(&self, text: &str) -> Result<Vec<f32>> {
        let mut g = self
            .runtime
            .lock()
            .map_err(|_| anyhow::anyhow!("TTS lock poisoned"))?;
        if g.is_none() {
            *g = Some(PocketTtsRuntime::load()?);
        }
        let rt = g.as_ref().context("Pocket TTS runtime unavailable")?;
        let t0 = std::time::Instant::now();
        let pcm = rt.synthesize(text)?;
        info!(
            "Pocket TTS (Eve) synthesized {:.2}s audio in {} ms",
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
        if Self::assets_present() {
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
        } else {
            info!("Pocket TTS weights not yet downloaded; using OS TTS fallback");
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
    "eve.safetensors",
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

    #[cfg(not(target_os = "windows"))]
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

fn download_to_file(url: &str, dest: &Path) -> Result<()> {
    let resp = ureq::get(url)
        .set("User-Agent", "QuickSTT/1.0")
        .timeout(std::time::Duration::from_secs(300))
        .call()
        .with_context(|| format!("GET {} failed", url))?;
    let part = dest.with_extension("part");
    if let Some(parent) = part.parent() {
        std::fs::create_dir_all(parent)?;
    }
    {
        let mut r = resp.into_reader();
        let mut out = std::fs::File::create(&part)?;
        let mut buf = [0u8; 65536];
        loop {
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
        }
        out.flush()?;
    }
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    std::fs::rename(&part, dest)?;
    Ok(())
}

fn download_onnxruntime_into(dir: &Path) -> Result<()> {
    #[cfg(not(target_os = "windows"))]
    {
        let (url, target_name) = if cfg!(target_arch = "aarch64") {
            (
                "https://github.com/microsoft/onnxruntime/releases/download/v1.19.2/onnxruntime-linux-aarch64-1.19.2.tgz",
                "libonnxruntime.so",
            )
        } else {
            (
                "https://github.com/microsoft/onnxruntime/releases/download/v1.19.2/onnxruntime-linux-x64-1.19.2.tgz",
                "libonnxruntime.so",
            )
        };
        let tgz = dir.join("ort.tgz.part");
        download_to_file(url, &tgz)?;
        let f = std::fs::File::open(&tgz)?;
        let dec = flate2::read::GzDecoder::new(f);
        let mut tar = tar::Archive::new(dec);
        for entry in tar.entries()? {
            let mut e = entry?;
            let path = e.path()?.to_path_buf();
            if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
                if fname == "libonnxruntime.so.1.19.2" || fname == "libonnxruntime.so" {
                    let mut out = std::fs::File::create(dir.join(target_name))?;
                    std::io::copy(&mut e, &mut out)?;
                    break;
                }
            }
        }
        let _ = std::fs::remove_file(&tgz);
    }
    #[cfg(target_os = "windows")]
    {
        let url = if cfg!(target_arch = "aarch64") {
            "https://github.com/microsoft/onnxruntime/releases/download/v1.19.2/onnxruntime-win-arm64-1.19.2.zip"
        } else {
            "https://github.com/microsoft/onnxruntime/releases/download/v1.19.2/onnxruntime-win-x64-1.19.2.zip"
        };
        let zip_p = dir.join("ort.zip.part");
        download_to_file(url, &zip_p)?;
        let f = std::fs::File::open(&zip_p)?;
        let mut arc = zip::ZipArchive::new(f)?;
        for i in 0..arc.len() {
            let mut e = arc.by_index(i)?;
            if e.name().ends_with("onnxruntime.dll") {
                let mut out = std::fs::File::create(dir.join("onnxruntime.dll"))?;
                std::io::copy(&mut e, &mut out)?;
                break;
            }
        }
        let _ = std::fs::remove_file(&zip_p);
    }
    Ok(())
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

        let sf = load_safetensors(&dir.join("eve.safetensors")).unwrap();
        assert!(sf.contains_key("transformer.layers.0.self_attn/cache"));
    }

    #[test]
    fn synthesize_eve_live_if_present() {
        if !TtsEngine::assets_present() {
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
