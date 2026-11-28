//! Dynamic AMD FidelityFX SDK 2.x (FSR 4.1.2 / 3.1.x) DX12 upscaler bridge.
//!
//! Loads the signed AMD FidelityFX loader (`amd_fidelityfx_loader_dx12.dll`,
//! which delegates to `amd_fidelityfx_upscaler_dx12.dll` in the same folder)
//! dynamically via `LoadLibraryExW` + `GetProcAddress`. If `fidelityfx_dir` is
//! unset or the DLLs are absent/incompatible, VIctory falls back silently to
//! the standard swap-chain copy path without crashing.
//!
//! Configuration:
//! - `VICTORY_FSR=1`: explicitly enables the Present-stage FSR pass (OFF by
//!   default so it never duplicates the title's own upscaler unless requested).
//! - `VICTORY_FIDELITYFX_DIR` (takes precedence) or `[paths].fidelityfx_dir` in
//!   `victory.toml`: folder containing the AMD FidelityFX SDK 2.4.0 DX12 DLLs.
//! - `VICTORY_FSR_OUTPUT=WxH`: target upscaled presentation resolution (when
//!   unset, runs native AA at the presented texture's resolution).
//! - `VICTORY_FSR_VERSION=<substr>`: optional version selector (e.g. `4.1.2`,
//!   `3.1.6`); by default prefers the highest `4.1.*` / `4.*` provider exposed
//!   by the loader/driver.
//! - `VICTORY_FSR_SHARPNESS=<0.0..1.0>`: RCAS sharpening strength (default
//!   `0.2`; `0` disables RCAS).

use std::ffi::{CStr, OsStr, c_char, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
};

// ---------------------------------------------------------------------------
// AMD FidelityFX API (ffx_api 1.x / SDK 2.4.0) C ABI definitions
// ---------------------------------------------------------------------------

type FfxContext = *mut c_void;
type FfxReturnCode = i32;

const FFX_API_RETURN_OK: FfxReturnCode = 0;

const FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12: u64 = 0x0000_0002;
const FFX_API_QUERY_DESC_TYPE_GET_VERSIONS: u64 = 0x0000_0004;
const FFX_API_DESC_TYPE_OVERRIDE_VERSION: u64 = 0x0000_0005;

const FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE: u64 = 0x0001_0000;
const FFX_API_DISPATCH_DESC_TYPE_UPSCALE: u64 = 0x0001_0001;

const FFX_UPSCALE_ENABLE_HIGH_DYNAMIC_RANGE: u32 = 1 << 0;
const FFX_UPSCALE_ENABLE_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_UPSCALE_ENABLE_AUTO_EXPOSURE: u32 = 1 << 5;
const FFX_UPSCALE_ENABLE_NON_LINEAR_COLORSPACE: u32 = 1 << 8;

const FFX_API_RESOURCE_TYPE_TEXTURE2D: u32 = 2;

const FFX_API_RESOURCE_USAGE_READ_ONLY: u32 = 0;
const FFX_API_RESOURCE_USAGE_RENDERTARGET: u32 = 1 << 0;
const FFX_API_RESOURCE_USAGE_UAV: u32 = 1 << 1;
const FFX_API_RESOURCE_USAGE_DEPTHTARGET: u32 = 1 << 2;

const FFX_API_RESOURCE_STATE_COMMON: u32 = 1 << 0;
const FFX_API_RESOURCE_STATE_UNORDERED_ACCESS: u32 = 1 << 1;
const FFX_API_RESOURCE_STATE_COMPUTE_READ: u32 = 1 << 2;
const FFX_API_RESOURCE_STATE_PIXEL_READ: u32 = 1 << 3;
const FFX_API_RESOURCE_STATE_COPY_SRC: u32 = 1 << 4;
const FFX_API_RESOURCE_STATE_COPY_DEST: u32 = 1 << 5;
const FFX_API_RESOURCE_STATE_PRESENT: u32 = 1 << 7;
const FFX_API_RESOURCE_STATE_RENDER_TARGET: u32 = 1 << 8;

const FFX_API_SURFACE_FORMAT_UNKNOWN: u32 = 0;
const FFX_API_SURFACE_FORMAT_R32G32B32A32_TYPELESS: u32 = 1;
const FFX_API_SURFACE_FORMAT_R32G32B32A32_UINT: u32 = 2;
const FFX_API_SURFACE_FORMAT_R32G32B32A32_FLOAT: u32 = 3;
const FFX_API_SURFACE_FORMAT_R16G16B16A16_FLOAT: u32 = 4;
const FFX_API_SURFACE_FORMAT_R32G32B32_FLOAT: u32 = 5;
const FFX_API_SURFACE_FORMAT_R32G32_FLOAT: u32 = 6;
const FFX_API_SURFACE_FORMAT_R8_UINT: u32 = 7;
const FFX_API_SURFACE_FORMAT_R32_UINT: u32 = 8;
const FFX_API_SURFACE_FORMAT_R8G8B8A8_TYPELESS: u32 = 9;
const FFX_API_SURFACE_FORMAT_R8G8B8A8_UNORM: u32 = 10;
const FFX_API_SURFACE_FORMAT_R8G8B8A8_SNORM: u32 = 11;
const FFX_API_SURFACE_FORMAT_R8G8B8A8_SRGB: u32 = 12;
const FFX_API_SURFACE_FORMAT_B8G8R8A8_TYPELESS: u32 = 13;
const FFX_API_SURFACE_FORMAT_B8G8R8A8_UNORM: u32 = 14;
const FFX_API_SURFACE_FORMAT_B8G8R8A8_SRGB: u32 = 15;
const FFX_API_SURFACE_FORMAT_R11G11B10_FLOAT: u32 = 16;
const FFX_API_SURFACE_FORMAT_R10G10B10A2_UNORM: u32 = 17;
const FFX_API_SURFACE_FORMAT_R16G16_FLOAT: u32 = 18;
const FFX_API_SURFACE_FORMAT_R16G16_UINT: u32 = 19;
const FFX_API_SURFACE_FORMAT_R16G16_SINT: u32 = 20;
const FFX_API_SURFACE_FORMAT_R16_FLOAT: u32 = 21;
const FFX_API_SURFACE_FORMAT_R16_UINT: u32 = 22;
const FFX_API_SURFACE_FORMAT_R16_UNORM: u32 = 23;
const FFX_API_SURFACE_FORMAT_R16_SNORM: u32 = 24;
const FFX_API_SURFACE_FORMAT_R8_UNORM: u32 = 25;
const FFX_API_SURFACE_FORMAT_R8G8_UNORM: u32 = 26;
const FFX_API_SURFACE_FORMAT_R8G8_UINT: u32 = 27;
const FFX_API_SURFACE_FORMAT_R32_FLOAT: u32 = 28;
const FFX_API_SURFACE_FORMAT_R9G9B9E5_SHAREDEXP: u32 = 29;
const FFX_API_SURFACE_FORMAT_R16G16B16A16_TYPELESS: u32 = 30;
const FFX_API_SURFACE_FORMAT_R32G32_TYPELESS: u32 = 31;
const FFX_API_SURFACE_FORMAT_R10G10B10A2_TYPELESS: u32 = 32;
const FFX_API_SURFACE_FORMAT_R16G16_TYPELESS: u32 = 33;
const FFX_API_SURFACE_FORMAT_R16_TYPELESS: u32 = 34;
const FFX_API_SURFACE_FORMAT_R8_TYPELESS: u32 = 35;
const FFX_API_SURFACE_FORMAT_R8G8_TYPELESS: u32 = 36;
const FFX_API_SURFACE_FORMAT_R32_TYPELESS: u32 = 37;

#[repr(C)]
#[derive(Clone, Copy)]
struct FfxApiHeader {
    type_: u64,
    p_next: *mut FfxApiHeader,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FfxApiDimensions2D {
    width: u32,
    height: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FfxApiFloatCoords2D {
    x: f32,
    y: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FfxApiResourceDescription {
    type_: u32,
    format: u32,
    width: u32,
    height: u32,
    depth: u32,
    mip_count: u32,
    flags: u32,
    usage: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FfxApiResource {
    resource: *mut c_void,
    description: FfxApiResourceDescription,
    state: u32,
}

impl Default for FfxApiResource {
    fn default() -> Self {
        Self {
            resource: std::ptr::null_mut(),
            description: FfxApiResourceDescription::default(),
            state: 0,
        }
    }
}

#[repr(C)]
struct FfxCreateBackendDX12Desc {
    header: FfxApiHeader,
    device: *mut c_void,
}

#[repr(C)]
struct FfxQueryDescGetVersions {
    header: FfxApiHeader,
    create_desc_type: u64,
    device: *mut c_void,
    output_count: *mut u64,
    version_ids: *mut u64,
    version_names: *mut *const c_char,
}

#[repr(C)]
struct FfxOverrideVersion {
    header: FfxApiHeader,
    version_id: u64,
}

type FfxApiMessageFn = unsafe extern "C" fn(type_: u32, message: *const u16);

#[repr(C)]
struct FfxCreateContextDescUpscale {
    header: FfxApiHeader,
    flags: u32,
    max_render_size: FfxApiDimensions2D,
    max_upscale_size: FfxApiDimensions2D,
    fp_message: Option<FfxApiMessageFn>,
}

#[repr(C)]
struct FfxDispatchDescUpscale {
    header: FfxApiHeader,
    command_list: *mut c_void,
    color: FfxApiResource,
    depth: FfxApiResource,
    motion_vectors: FfxApiResource,
    exposure: FfxApiResource,
    reactive: FfxApiResource,
    transparency_and_composition: FfxApiResource,
    output: FfxApiResource,
    jitter_offset: FfxApiFloatCoords2D,
    motion_vector_scale: FfxApiFloatCoords2D,
    render_size: FfxApiDimensions2D,
    upscale_size: FfxApiDimensions2D,
    enable_sharpening: bool,
    sharpness: f32,
    frame_time_delta: f32,
    pre_exposure: f32,
    reset: bool,
    camera_near: f32,
    camera_far: f32,
    camera_fov_angle_vertical: f32,
    view_space_to_meters_factor: f32,
    flags: u32,
}

const _: () = {
    assert!(size_of::<FfxApiHeader>() == 16);
    assert!(size_of::<FfxApiResourceDescription>() == 32);
    assert!(size_of::<FfxApiResource>() == 48);
    assert!(size_of::<FfxCreateBackendDX12Desc>() == 24);
    assert!(size_of::<FfxOverrideVersion>() == 24);
    assert!(size_of::<FfxCreateContextDescUpscale>() == 48);
    assert!(size_of::<FfxDispatchDescUpscale>() == 432);
};

type FnCreateContext =
    unsafe extern "C" fn(*mut FfxContext, *mut FfxApiHeader, *const c_void) -> FfxReturnCode;
type FnDestroyContext = unsafe extern "C" fn(*mut FfxContext, *const c_void) -> FfxReturnCode;
type FnConfigure = unsafe extern "C" fn(*mut FfxContext, *const FfxApiHeader) -> FfxReturnCode;
type FnQuery = unsafe extern "C" fn(*mut FfxContext, *mut FfxApiHeader) -> FfxReturnCode;
type FnDispatch = unsafe extern "C" fn(*mut FfxContext, *const FfxApiHeader) -> FfxReturnCode;

// ---------------------------------------------------------------------------
// Configuration & telemetry
// ---------------------------------------------------------------------------

static CONFIGURED_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
/// `[0]`: dispatches, `[1]`: CPU dispatch recording microseconds, `[2]`: packed
/// `(render_w << 48 | render_h << 32 | out_w << 16 | out_h)`.
static STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static ACTIVE_VERSION: Mutex<Option<String>> = Mutex::new(None);

/// Sets the configured FidelityFX SDK DLL directory from `victory.toml` / CLI.
/// `VICTORY_FIDELITYFX_DIR` still takes precedence if set in the environment.
pub fn set_dir(dir: Option<PathBuf>) {
    *CONFIGURED_DIR.lock().unwrap_or_else(|e| e.into_inner()) = dir;
}

fn resolve_dir_with(
    env_dir: Option<std::ffi::OsString>,
    configured: Option<PathBuf>,
) -> Option<PathBuf> {
    env_dir
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or(configured)
        .filter(|p| !p.as_os_str().is_empty())
}

fn resolved_dir() -> Option<PathBuf> {
    let configured = CONFIGURED_DIR.lock().unwrap_or_else(|e| e.into_inner()).clone();
    resolve_dir_with(std::env::var_os("VICTORY_FIDELITYFX_DIR"), configured)
}

fn requested_with(flag: Option<&std::ffi::OsStr>, has_dir: bool) -> bool {
    has_dir && flag.is_some_and(|v| v == "1")
}

/// Whether Present-stage FSR is enabled (strictly opt-in via `VICTORY_FSR=1`
/// together with a configured FidelityFX directory).
pub(crate) fn requested() -> bool {
    let flag = std::env::var_os("VICTORY_FSR");
    requested_with(flag.as_deref(), resolved_dir().is_some())
}

fn parse_size(raw: &str) -> Option<(u32, u32)> {
    let (w, h) = raw.trim().split_once(['x', 'X'])?;
    let w = w.trim().parse::<u32>().ok()?;
    let h = h.trim().parse::<u32>().ok()?;
    if (320..=7680).contains(&w) && (180..=4320).contains(&h) {
        Some((w, h))
    } else {
        None
    }
}

/// Desired presentation output resolution when FSR is active:
/// `VICTORY_FSR_OUTPUT=WxH` if set and valid, otherwise the presented texture's
/// own dimensions (native AA mode).
pub(crate) fn target_output_size(render_size: (u32, u32)) -> (u32, u32) {
    static OUTPUT: OnceLock<Option<(u32, u32)>> = OnceLock::new();
    let asked = *OUTPUT.get_or_init(|| {
        std::env::var("VICTORY_FSR_OUTPUT")
            .ok()
            .and_then(|v| parse_size(&v))
    });
    asked.unwrap_or(render_size)
}

fn configured_sharpness() -> Option<f32> {
    static SHARP: OnceLock<Option<f32>> = OnceLock::new();
    *SHARP.get_or_init(|| {
        let s = std::env::var("VICTORY_FSR_SHARPNESS")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .unwrap_or(0.2);
        if s > 0.0 {
            Some(s.clamp(0.0, 1.0))
        } else {
            None
        }
    })
}

/// Logs the per-frame FSR dispatch summary once per second when active.
pub(crate) fn stats_line(frames: f64) {
    let dispatches = STATS[0].swap(0, Ordering::Relaxed);
    let us = STATS[1].swap(0, Ordering::Relaxed);
    if dispatches == 0 {
        return;
    }
    let packed = STATS[2].load(Ordering::Relaxed);
    let rw = (packed >> 48) as u16;
    let rh = ((packed >> 32) & 0xffff) as u16;
    let ow = ((packed >> 16) & 0xffff) as u16;
    let oh = (packed & 0xffff) as u16;
    let version = ACTIVE_VERSION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(|| "default".into());
    tracing::info!(
        "AMD FidelityFX FSR ({version}): {:.2} ms/frame CPU dispatch ({:.1} dispatches/frame, {rw}x{rh} -> {ow}x{oh})",
        us as f64 / 1000.0 / frames,
        dispatches as f64 / frames
    );
}

// ---------------------------------------------------------------------------
// Dynamic DLL loader
// ---------------------------------------------------------------------------

struct FfxLibrary {
    loader: HMODULE,
    upscaler: Option<HMODULE>,
    loader_path: PathBuf,
    create_context: FnCreateContext,
    destroy_context: FnDestroyContext,
    _configure: FnConfigure,
    query: FnQuery,
    dispatch: FnDispatch,
}

// SAFETY: FFX API entry points are immutable function pointers resolved from
// loaded process modules; contexts are synchronized by the owning Presenter
// mutex.
unsafe impl Send for FfxLibrary {}
unsafe impl Sync for FfxLibrary {}

impl Drop for FfxLibrary {
    fn drop(&mut self) {
        // SAFETY: handles returned by LoadLibraryExW owned exclusively here.
        unsafe {
            if !self.loader.is_null() {
                FreeLibrary(self.loader);
            }
            if let Some(up) = self.upscaler
                && !up.is_null()
            {
                FreeLibrary(up);
            }
        }
    }
}

fn wide_null(path: &OsStr) -> Vec<u16> {
    path.encode_wide().chain(std::iter::once(0)).collect()
}

fn load_symbol<T: Copy>(module: HMODULE, name: &'static [u8]) -> Result<T, String> {
    // SAFETY: `module` is a live HMODULE and `name` is NUL-terminated ASCII.
    let proc = unsafe { GetProcAddress(module, name.as_ptr()) };
    let Some(proc) = proc else {
        let label = CStr::from_bytes_with_nul(name)
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "<invalid>".into());
        return Err(format!("missing export {label}"));
    };
    // SAFETY: caller supplies the exact C function pointer signature matching
    // `ffx_api.h`.
    Ok(unsafe { std::mem::transmute_copy(&proc) })
}

impl FfxLibrary {
    fn load_from_dir(dir: &Path) -> Result<Self, String> {
        if !dir.is_dir() {
            return Err(format!(
                "fidelityfx_dir does not exist or is not a directory: {}",
                dir.display()
            ));
        }
        let candidates = [
            dir.join("amd_fidelityfx_loader_dx12.dll"),
            dir.join("amd_fidelityfx_dx12.dll"),
        ];
        let Some(loader_path) = candidates.into_iter().find(|p| p.is_file()) else {
            return Err(format!(
                "amd_fidelityfx_loader_dx12.dll not found in {}",
                dir.display()
            ));
        };

        // Preload sibling upscaler DLL if present so the loader resolves it
        // cleanly from the same directory without touching process-wide PATH.
        let upscaler_path = dir.join("amd_fidelityfx_upscaler_dx12.dll");
        let upscaler = if upscaler_path.is_file() {
            let wide = wide_null(upscaler_path.as_os_str());
            // SAFETY: NUL-terminated UTF-16 path.
            let h = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
            if h.is_null() {
                tracing::warn!(
                    path = %upscaler_path.display(),
                    "failed to preload amd_fidelityfx_upscaler_dx12.dll; continuing with loader"
                );
                None
            } else {
                Some(h)
            }
        } else {
            None
        };

        let wide = wide_null(loader_path.as_os_str());
        // SAFETY: NUL-terminated UTF-16 path; LOAD_WITH_ALTERED_SEARCH_PATH
        // searches the loader DLL's own directory first for sibling modules.
        let loader = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if loader.is_null() {
            if let Some(up) = upscaler {
                // SAFETY: handle loaded above.
                unsafe { FreeLibrary(up) };
            }
            return Err(format!("LoadLibraryExW failed for {}", loader_path.display()));
        }

        let resolved = (|| -> Result<Self, String> {
            Ok(Self {
                loader,
                upscaler,
                loader_path,
                create_context: load_symbol(loader, b"ffxCreateContext\0")?,
                destroy_context: load_symbol(loader, b"ffxDestroyContext\0")?,
                _configure: load_symbol(loader, b"ffxConfigure\0")?,
                query: load_symbol(loader, b"ffxQuery\0")?,
                dispatch: load_symbol(loader, b"ffxDispatch\0")?,
            })
        })();
        if resolved.is_err() {
            // SAFETY: handles loaded above, released on failure.
            unsafe {
                FreeLibrary(loader);
                if let Some(up) = upscaler {
                    FreeLibrary(up);
                }
            }
        }
        resolved
    }
}

fn shared_library() -> Option<&'static FfxLibrary> {
    static LIB: OnceLock<Option<FfxLibrary>> = OnceLock::new();
    LIB.get_or_init(|| {
        if !requested() {
            return None;
        }
        let dir = resolved_dir()?;
        match FfxLibrary::load_from_dir(&dir) {
            Ok(lib) => {
                tracing::info!(
                    loader = %lib.loader_path.display(),
                    upscaler_preloaded = lib.upscaler.is_some(),
                    "loaded AMD FidelityFX DX12 SDK runtime"
                );
                Some(lib)
            }
            Err(reason) => {
                tracing::warn!(
                    reason = %reason,
                    "AMD FidelityFX FSR disabled; falling back to standard presentation"
                );
                None
            }
        }
    })
    .as_ref()
}

// ---------------------------------------------------------------------------
// Format & state translation helpers
// ---------------------------------------------------------------------------

fn dxgi_to_ffx_format(format: DXGI_FORMAT) -> u32 {
    match format {
        DXGI_FORMAT_R32G32B32A32_TYPELESS => FFX_API_SURFACE_FORMAT_R32G32B32A32_TYPELESS,
        DXGI_FORMAT_R32G32B32A32_UINT => FFX_API_SURFACE_FORMAT_R32G32B32A32_UINT,
        DXGI_FORMAT_R32G32B32A32_FLOAT => FFX_API_SURFACE_FORMAT_R32G32B32A32_FLOAT,
        DXGI_FORMAT_R16G16B16A16_FLOAT => FFX_API_SURFACE_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R32G32B32_FLOAT => FFX_API_SURFACE_FORMAT_R32G32B32_FLOAT,
        DXGI_FORMAT_R32G32_FLOAT => FFX_API_SURFACE_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R8_UINT => FFX_API_SURFACE_FORMAT_R8_UINT,
        DXGI_FORMAT_R32_UINT => FFX_API_SURFACE_FORMAT_R32_UINT,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => FFX_API_SURFACE_FORMAT_R8G8B8A8_TYPELESS,
        DXGI_FORMAT_R8G8B8A8_UNORM => FFX_API_SURFACE_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_R8G8B8A8_SNORM => FFX_API_SURFACE_FORMAT_R8G8B8A8_SNORM,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => FFX_API_SURFACE_FORMAT_R8G8B8A8_SRGB,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => FFX_API_SURFACE_FORMAT_B8G8R8A8_TYPELESS,
        DXGI_FORMAT_B8G8R8A8_UNORM => FFX_API_SURFACE_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => FFX_API_SURFACE_FORMAT_B8G8R8A8_SRGB,
        DXGI_FORMAT_R11G11B10_FLOAT => FFX_API_SURFACE_FORMAT_R11G11B10_FLOAT,
        DXGI_FORMAT_R10G10B10A2_UNORM => FFX_API_SURFACE_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_R16G16_FLOAT => FFX_API_SURFACE_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R16G16_UINT => FFX_API_SURFACE_FORMAT_R16G16_UINT,
        DXGI_FORMAT_R16G16_SINT => FFX_API_SURFACE_FORMAT_R16G16_SINT,
        DXGI_FORMAT_R16_FLOAT => FFX_API_SURFACE_FORMAT_R16_FLOAT,
        DXGI_FORMAT_R16_UINT => FFX_API_SURFACE_FORMAT_R16_UINT,
        DXGI_FORMAT_R16_UNORM => FFX_API_SURFACE_FORMAT_R16_UNORM,
        DXGI_FORMAT_R16_SNORM => FFX_API_SURFACE_FORMAT_R16_SNORM,
        DXGI_FORMAT_R8_UNORM => FFX_API_SURFACE_FORMAT_R8_UNORM,
        DXGI_FORMAT_R8G8_UNORM => FFX_API_SURFACE_FORMAT_R8G8_UNORM,
        DXGI_FORMAT_R8G8_UINT => FFX_API_SURFACE_FORMAT_R8G8_UINT,
        DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_D32_FLOAT => FFX_API_SURFACE_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R9G9B9E5_SHAREDEXP => FFX_API_SURFACE_FORMAT_R9G9B9E5_SHAREDEXP,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => FFX_API_SURFACE_FORMAT_R16G16B16A16_TYPELESS,
        DXGI_FORMAT_R32G32_TYPELESS => FFX_API_SURFACE_FORMAT_R32G32_TYPELESS,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => FFX_API_SURFACE_FORMAT_R10G10B10A2_TYPELESS,
        DXGI_FORMAT_R16G16_TYPELESS => FFX_API_SURFACE_FORMAT_R16G16_TYPELESS,
        DXGI_FORMAT_R16_TYPELESS => FFX_API_SURFACE_FORMAT_R16_TYPELESS,
        DXGI_FORMAT_R8_TYPELESS => FFX_API_SURFACE_FORMAT_R8_TYPELESS,
        DXGI_FORMAT_R8G8_TYPELESS => FFX_API_SURFACE_FORMAT_R8G8_TYPELESS,
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32G8X24_TYPELESS => {
            FFX_API_SURFACE_FORMAT_R32_TYPELESS
        }
        _ => FFX_API_SURFACE_FORMAT_UNKNOWN,
    }
}

fn d3d12_state_to_ffx(state: D3D12_RESOURCE_STATES) -> u32 {
    if state == D3D12_RESOURCE_STATE_COMMON {
        return FFX_API_RESOURCE_STATE_COMMON;
    }
    if state.contains(D3D12_RESOURCE_STATE_UNORDERED_ACCESS) {
        return FFX_API_RESOURCE_STATE_UNORDERED_ACCESS;
    }
    if state.contains(D3D12_RESOURCE_STATE_RENDER_TARGET) {
        return FFX_API_RESOURCE_STATE_RENDER_TARGET;
    }
    if state.contains(D3D12_RESOURCE_STATE_COPY_DEST) {
        return FFX_API_RESOURCE_STATE_COPY_DEST;
    }
    if state.contains(D3D12_RESOURCE_STATE_COPY_SOURCE) {
        return FFX_API_RESOURCE_STATE_COPY_SRC;
    }
    let compute = state.contains(D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    let pixel = state.contains(D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    match (compute, pixel) {
        (true, true) => FFX_API_RESOURCE_STATE_COMPUTE_READ | FFX_API_RESOURCE_STATE_PIXEL_READ,
        (true, false) => FFX_API_RESOURCE_STATE_COMPUTE_READ,
        (false, true) => FFX_API_RESOURCE_STATE_PIXEL_READ,
        (false, false) => FFX_API_RESOURCE_STATE_PRESENT,
    }
}

fn wrap_d3d12_resource(resource: &ID3D12Resource, state: D3D12_RESOURCE_STATES) -> FfxApiResource {
    // SAFETY: live D3D12 resource.
    let desc = unsafe { resource.GetDesc() };
    let mut usage = FFX_API_RESOURCE_USAGE_READ_ONLY;
    if desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET) {
        usage |= FFX_API_RESOURCE_USAGE_RENDERTARGET;
    }
    if desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        usage |= FFX_API_RESOURCE_USAGE_UAV;
    }
    if desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL) {
        usage |= FFX_API_RESOURCE_USAGE_DEPTHTARGET;
    }
    FfxApiResource {
        resource: resource.as_raw(),
        description: FfxApiResourceDescription {
            type_: FFX_API_RESOURCE_TYPE_TEXTURE2D,
            format: dxgi_to_ffx_format(desc.Format),
            width: desc.Width as u32,
            height: desc.Height,
            depth: u32::from(desc.DepthOrArraySize),
            mip_count: u32::from(desc.MipLevels),
            flags: 0,
            usage,
        },
        state: d3d12_state_to_ffx(state),
    }
}

fn is_hdr_format(format: DXGI_FORMAT) -> bool {
    matches!(
        format,
        DXGI_FORMAT_R16G16B16A16_FLOAT
            | DXGI_FORMAT_R32G32B32A32_FLOAT
            | DXGI_FORMAT_R11G11B10_FLOAT
            | DXGI_FORMAT_R9G9B9E5_SHAREDEXP
    )
}

fn pick_preferred_version(
    versions: &[(u64, String)],
    requested_override: Option<&str>,
) -> Option<(u64, String)> {
    if let Some(needle) = requested_override.map(str::trim).filter(|s| !s.is_empty())
        && let Some(found) = versions.iter().find(|(_, name)| name.contains(needle))
    {
        return Some(found.clone());
    }
    // Prefer FSR 4.1.* (e.g. 4.1.2), then any 4.*, otherwise let the loader
    // pick its highest compatible provider.
    versions
        .iter()
        .find(|(_, name)| name.contains("4.1."))
        .or_else(|| versions.iter().find(|(_, name)| name.starts_with('4') || name.contains(" 4.")))
        .cloned()
        .or_else(|| versions.first().cloned())
}

unsafe extern "C" fn ffx_log_callback(msg_type: u32, message: *const u16) {
    if message.is_null() {
        return;
    }
    let mut len = 0usize;
    // SAFETY: NUL-terminated UTF-16 message from the FFX runtime, bounded to
    // avoid scanning unbounded memory on a malformed pointer.
    unsafe {
        while len < 1024 && *message.add(len) != 0 {
            len += 1;
        }
    }
    // SAFETY: bounded slice verified above.
    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(message, len) });
    if msg_type == 0 {
        tracing::error!(target: "victory_gpu::fidelityfx", "{text}");
    } else {
        tracing::warn!(target: "victory_gpu::fidelityfx", "{text}");
    }
}

// ---------------------------------------------------------------------------
// Upscaler inputs & D3D12 context bridge
// ---------------------------------------------------------------------------

/// Native D3D12 inputs for an FSR upscaling pass. When `depth` or
/// `motion_vectors` are `None` (present-stage bridge before G-buffer pass
/// hooks), [`FsrUpscaler`] supplies render-sized fallback textures so the
/// signed AMD FSR 4.1.2 pipeline executes cleanly end-to-end.
pub(crate) struct FsrInputs<'a> {
    pub color: &'a ID3D12Resource,
    pub color_state: D3D12_RESOURCE_STATES,
    pub depth: Option<(&'a ID3D12Resource, D3D12_RESOURCE_STATES)>,
    pub motion_vectors: Option<(&'a ID3D12Resource, D3D12_RESOURCE_STATES)>,
    pub render_size: (u32, u32),
    pub upscale_size: (u32, u32),
    pub jitter: (f32, f32),
    pub reset: bool,
    pub frame_time_ms: f32,
}

pub(crate) struct FsrUpscaler {
    lib: &'static FfxLibrary,
    ctx: FfxContext,
    version_name: String,
    render_size: (u32, u32),
    upscale_size: (u32, u32),
    output_format: DXGI_FORMAT,
    hdr: bool,
    output: ID3D12Resource,
    fallback_depth: ID3D12Resource,
    fallback_mv: ID3D12Resource,
    last_dispatch: Option<Instant>,
    first_frame: bool,
}

// SAFETY: owned exclusively behind `Host::presenter` mutex; D3D12 resources
// are thread-safe and FFX context calls are serialized under that mutex.
unsafe impl Send for FsrUpscaler {}

impl Drop for FsrUpscaler {
    fn drop(&mut self) {
        if !self.ctx.is_null() {
            // SAFETY: caller settles GPU before dropping Presenter / recreating
            // the upscaler; `ctx` was created by `self.lib.create_context`.
            let rc = unsafe { (self.lib.destroy_context)(&mut self.ctx, std::ptr::null()) };
            if rc != FFX_API_RETURN_OK {
                tracing::warn!(rc, "ffxDestroyContext returned error");
            }
            self.ctx = std::ptr::null_mut();
        }
    }
}

fn create_texture_2d(
    device: &ID3D12Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
    initial_state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: valid D3D12 device and default-heap 2D texture descriptor.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                initial_state,
                None,
                &mut resource,
            )
            .map_err(|e| format!("CreateCommittedResource ({width}x{height} fmt={}) failed: {e}", format.0))?;
    }
    resource.ok_or_else(|| "CreateCommittedResource returned null resource".into())
}

fn query_upscaler_versions(lib: &FfxLibrary, device: &ID3D12Device) -> Vec<(u64, String)> {
    let mut count = 0u64;
    let mut query = FfxQueryDescGetVersions {
        header: FfxApiHeader {
            type_: FFX_API_QUERY_DESC_TYPE_GET_VERSIONS,
            p_next: std::ptr::null_mut(),
        },
        create_desc_type: FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE,
        device: device.as_raw(),
        output_count: &mut count,
        version_ids: std::ptr::null_mut(),
        version_names: std::ptr::null_mut(),
    };
    // SAFETY: null context version query per `ffx_api.h`.
    let rc = unsafe { (lib.query)(std::ptr::null_mut(), &mut query.header) };
    if rc != FFX_API_RETURN_OK || count == 0 {
        return Vec::new();
    }
    let n = (count as usize).min(64);
    let mut ids = vec![0u64; n];
    let mut names: Vec<*const c_char> = vec![std::ptr::null(); n];
    let mut out_count = n as u64;
    query.output_count = &mut out_count;
    query.version_ids = ids.as_mut_ptr();
    query.version_names = names.as_mut_ptr();
    // SAFETY: buffers sized to `out_count`.
    let rc = unsafe { (lib.query)(std::ptr::null_mut(), &mut query.header) };
    if rc != FFX_API_RETURN_OK {
        return Vec::new();
    }
    let filled = (out_count as usize).min(n);
    (0..filled)
        .map(|i| {
            let name = if names[i].is_null() {
                format!("{:#x}", ids[i])
            } else {
                // SAFETY: static version strings owned by the loaded FFX DLL.
                unsafe { CStr::from_ptr(names[i]) }.to_string_lossy().into_owned()
            };
            (ids[i], name)
        })
        .collect()
}

impl FsrUpscaler {
    /// Creates a new FSR upscaler context on `device` for `render_size ->
    /// upscale_size`, returning `None` if FidelityFX is not configured or the
    /// DLLs could not be loaded, and `Err` if context creation itself fails.
    pub(crate) fn try_create(
        device: &ID3D12Device,
        render_size: (u32, u32),
        upscale_size: (u32, u32),
        output_format: DXGI_FORMAT,
        color_format: DXGI_FORMAT,
    ) -> Result<Option<Self>, String> {
        let Some(lib) = shared_library() else {
            return Ok(None);
        };
        if upscale_size.0 < render_size.0 || upscale_size.1 < render_size.1 {
            return Err(format!(
                "refusing FSR downscale ({}x{} -> {}x{}); upscale_size must be >= render_size",
                render_size.0, render_size.1, upscale_size.0, upscale_size.1
            ));
        }
        let versions = query_upscaler_versions(lib, device);
        if !versions.is_empty() {
            let list: Vec<&str> = versions.iter().map(|(_, n)| n.as_str()).collect();
            tracing::info!(
                versions = ?list,
                "AMD FidelityFX upscaler versions available"
            );
        }
        let requested_override = std::env::var("VICTORY_FSR_VERSION").ok();
        let chosen = pick_preferred_version(&versions, requested_override.as_deref());

        let hdr = is_hdr_format(color_format);
        let mut flags = FFX_UPSCALE_ENABLE_AUTO_EXPOSURE | FFX_UPSCALE_ENABLE_DEPTH_INVERTED;
        if hdr {
            flags |= FFX_UPSCALE_ENABLE_HIGH_DYNAMIC_RANGE;
        } else {
            flags |= FFX_UPSCALE_ENABLE_NON_LINEAR_COLORSPACE;
        }

        let mut backend = FfxCreateBackendDX12Desc {
            header: FfxApiHeader {
                type_: FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12,
                p_next: std::ptr::null_mut(),
            },
            device: device.as_raw(),
        };
        let mut override_desc = chosen.as_ref().map(|(id, _)| FfxOverrideVersion {
            header: FfxApiHeader {
                type_: FFX_API_DESC_TYPE_OVERRIDE_VERSION,
                p_next: std::ptr::null_mut(),
            },
            version_id: *id,
        });
        if let Some(ov) = override_desc.as_mut() {
            backend.header.p_next = &mut ov.header;
        }
        let mut create = FfxCreateContextDescUpscale {
            header: FfxApiHeader {
                type_: FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE,
                p_next: &mut backend.header,
            },
            flags,
            max_render_size: FfxApiDimensions2D {
                width: render_size.0,
                height: render_size.1,
            },
            max_upscale_size: FfxApiDimensions2D {
                width: upscale_size.0,
                height: upscale_size.1,
            },
            fp_message: Some(ffx_log_callback),
        };
        let mut ctx: FfxContext = std::ptr::null_mut();
        // SAFETY: `create`, `backend`, and optional `override_desc` remain
        // pinned on the stack for the duration of `ffxCreateContext`.
        let rc = unsafe { (lib.create_context)(&mut ctx, &mut create.header, std::ptr::null()) };
        if rc != FFX_API_RETURN_OK || ctx.is_null() {
            return Err(format!(
                "ffxCreateContext failed (rc={rc}, render={}x{}, upscale={}x{}, chosen={:?})",
                render_size.0,
                render_size.1,
                upscale_size.0,
                upscale_size.1,
                chosen.as_ref().map(|(_, n)| n.as_str())
            ));
        }

        let output = create_texture_2d(
            device,
            upscale_size.0,
            upscale_size.1,
            output_format,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;
        let fallback_depth = create_texture_2d(
            device,
            render_size.0,
            render_size.1,
            DXGI_FORMAT_R32_FLOAT,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        )?;
        let fallback_mv = create_texture_2d(
            device,
            render_size.0,
            render_size.1,
            DXGI_FORMAT_R16G16_FLOAT,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        )?;

        let version_name = chosen
            .map(|(_, name)| name)
            .unwrap_or_else(|| "default".to_owned());
        *ACTIVE_VERSION.lock().unwrap_or_else(|e| e.into_inner()) = Some(version_name.clone());
        tracing::info!(
            version = %version_name,
            render = format_args!("{}x{}", render_size.0, render_size.1),
            upscale = format_args!("{}x{}", upscale_size.0, upscale_size.1),
            output_format = output_format.0,
            hdr,
            "AMD FidelityFX FSR upscaler context ready"
        );
        Ok(Some(Self {
            lib,
            ctx,
            version_name,
            render_size,
            upscale_size,
            output_format,
            hdr,
            output,
            fallback_depth,
            fallback_mv,
            last_dispatch: None,
            first_frame: true,
        }))
    }

    pub(crate) fn matches(
        &self,
        render_size: (u32, u32),
        upscale_size: (u32, u32),
        output_format: DXGI_FORMAT,
        color_format: DXGI_FORMAT,
    ) -> bool {
        self.render_size == render_size
            && self.upscale_size == upscale_size
            && self.output_format == output_format
            && self.hdr == is_hdr_format(color_format)
    }

    pub(crate) fn output_resource(&self) -> &ID3D12Resource {
        &self.output
    }

    /// Records the FSR upscale pass into `list`, writing into
    /// [`Self::output_resource`] (which enters and leaves in
    /// `D3D12_RESOURCE_STATE_UNORDERED_ACCESS`).
    pub(crate) fn dispatch(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        inputs: &FsrInputs<'_>,
    ) -> Result<(), String> {
        let started = Instant::now();
        let frame_time_delta = if inputs.frame_time_ms > 0.0 {
            inputs.frame_time_ms
        } else {
            self.last_dispatch
                .map_or(16.667, |prev| (started.duration_since(prev).as_secs_f32() * 1000.0).clamp(0.5, 500.0))
        };
        self.last_dispatch = Some(started);

        let (depth_res, depth_state) = inputs
            .depth
            .unwrap_or((&self.fallback_depth, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE));
        let (mv_res, mv_state) = inputs
            .motion_vectors
            .unwrap_or((&self.fallback_mv, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE));

        let sharpness = configured_sharpness();
        let desc = FfxDispatchDescUpscale {
            header: FfxApiHeader {
                type_: FFX_API_DISPATCH_DESC_TYPE_UPSCALE,
                p_next: std::ptr::null_mut(),
            },
            command_list: list.as_raw(),
            color: wrap_d3d12_resource(inputs.color, inputs.color_state),
            depth: wrap_d3d12_resource(depth_res, depth_state),
            motion_vectors: wrap_d3d12_resource(mv_res, mv_state),
            exposure: FfxApiResource::default(),
            reactive: FfxApiResource::default(),
            transparency_and_composition: FfxApiResource::default(),
            output: wrap_d3d12_resource(&self.output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            jitter_offset: FfxApiFloatCoords2D {
                x: inputs.jitter.0,
                y: inputs.jitter.1,
            },
            motion_vector_scale: FfxApiFloatCoords2D {
                x: -(inputs.render_size.0 as f32),
                y: -(inputs.render_size.1 as f32),
            },
            render_size: FfxApiDimensions2D {
                width: inputs.render_size.0,
                height: inputs.render_size.1,
            },
            upscale_size: FfxApiDimensions2D {
                width: inputs.upscale_size.0,
                height: inputs.upscale_size.1,
            },
            enable_sharpening: sharpness.is_some(),
            sharpness: sharpness.unwrap_or(0.0),
            frame_time_delta,
            pre_exposure: 1.0,
            reset: inputs.reset || self.first_frame,
            camera_near: 0.1,
            camera_far: 10000.0,
            camera_fov_angle_vertical: std::f32::consts::FRAC_PI_3,
            view_space_to_meters_factor: 1.0,
            flags: 0,
        };
        // SAFETY: `self.ctx` is live, `list` is open, and all wrapped D3D12
        // resources remain live until the command list completes on the GPU.
        let rc = unsafe { (self.lib.dispatch)(&mut self.ctx, &desc.header) };
        if rc != FFX_API_RETURN_OK {
            return Err(format!(
                "ffxDispatch failed (version={}, rc={rc})",
                self.version_name
            ));
        }
        self.first_frame = false;
        let us = started.elapsed().as_micros() as u64;
        let packed = (u64::from(inputs.render_size.0 as u16) << 48)
            | (u64::from(inputs.render_size.1 as u16) << 32)
            | (u64::from(inputs.upscale_size.0 as u16) << 16)
            | u64::from(inputs.upscale_size.1 as u16);
        STATS[0].fetch_add(1, Ordering::Relaxed);
        STATS[1].fetch_add(us, Ordering::Relaxed);
        STATS[2].store(packed, Ordering::Relaxed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn dir_resolution_prioritizes_env_and_handles_empty() {
        assert_eq!(
            resolve_dir_with(Some(OsString::from("from-env")), Some(PathBuf::from("from-file"))),
            Some(PathBuf::from("from-env"))
        );
        assert_eq!(
            resolve_dir_with(Some(OsString::new()), Some(PathBuf::from("from-file"))),
            Some(PathBuf::from("from-file"))
        );
        assert_eq!(resolve_dir_with(None, None), None);
    }

    #[test]
    fn present_fsr_is_strictly_opt_in() {
        assert!(!requested_with(None, true));
        assert!(!requested_with(Some(OsStr::new("0")), true));
        assert!(!requested_with(Some(OsStr::new("1")), false));
        assert!(requested_with(Some(OsStr::new("1")), true));
    }

    #[test]
    fn output_size_parser_validates_bounds() {
        assert_eq!(parse_size("3840x2160"), Some((3840, 2160)));
        assert_eq!(parse_size(" 2560 X 1440 "), Some((2560, 1440)));
        assert_eq!(parse_size("100x100"), None);
        assert_eq!(parse_size("invalid"), None);
    }

    #[test]
    fn format_mapping_covers_sdr_hdr_depth_and_motion_vectors() {
        assert_eq!(
            dxgi_to_ffx_format(DXGI_FORMAT_R8G8B8A8_UNORM),
            FFX_API_SURFACE_FORMAT_R8G8B8A8_UNORM
        );
        assert_eq!(
            dxgi_to_ffx_format(DXGI_FORMAT_B8G8R8A8_UNORM),
            FFX_API_SURFACE_FORMAT_B8G8R8A8_UNORM
        );
        assert_eq!(
            dxgi_to_ffx_format(DXGI_FORMAT_R16G16B16A16_FLOAT),
            FFX_API_SURFACE_FORMAT_R16G16B16A16_FLOAT
        );
        assert_eq!(
            dxgi_to_ffx_format(DXGI_FORMAT_R32_FLOAT),
            FFX_API_SURFACE_FORMAT_R32_FLOAT
        );
        assert_eq!(
            dxgi_to_ffx_format(DXGI_FORMAT_R16G16_FLOAT),
            FFX_API_SURFACE_FORMAT_R16G16_FLOAT
        );
    }

    #[test]
    fn preferred_version_selects_fsr_4_1_and_honors_override() {
        let versions = vec![
            (1, "3.1.6".to_owned()),
            (2, "4.0.2".to_owned()),
            (3, "4.1.2".to_owned()),
        ];
        assert_eq!(pick_preferred_version(&versions, None), Some((3, "4.1.2".to_owned())));
        assert_eq!(
            pick_preferred_version(&versions, Some("3.1.6")),
            Some((1, "3.1.6".to_owned()))
        );
        assert_eq!(pick_preferred_version(&[], None), None);
    }

    #[test]
    fn missing_dir_fails_cleanly_without_panicking() {
        let missing = Path::new("Z:\\definitely_nonexistent_fidelityfx_dir_victory_test");
        assert!(FfxLibrary::load_from_dir(missing).is_err());
    }
}
