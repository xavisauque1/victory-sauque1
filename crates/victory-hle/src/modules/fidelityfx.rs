//! HLE interception of `amd_fidelityfx_loader_xbox.dll`.
//!
//! Redirects the title's 5 FidelityFX API calls (`ffxCreateContext`,
//! `ffxDestroyContext`, `ffxConfigure`, `ffxQuery`, `ffxDispatch`) directly to
//! the host AMD FidelityFX SDK 2.4.0 DX12 runtime (`amd_fidelityfx_loader_dx12.dll`)
//! implemented in `victory_gpu::fidelityfx`, translating D3D12.X device,
//! command-list, and texture handles to their native host D3D12 counterparts.

use std::ffi::c_void;

use crate::{HleModule, hle_export};

/// Whether the HLE hook for `amd_fidelityfx_loader_xbox.dll` should be
/// registered (active when `fidelityfx_dir` contains the host DX12 loader and
/// `VICTORY_FFX_HLE` is not set to `0` / `off`).
pub(crate) fn enabled() -> bool {
    victory_gpu::fidelityfx::hle_enabled()
}

#[allow(non_snake_case)]
unsafe extern "system" fn ffxCreateContext(
    context: *mut *mut c_void,
    desc: *mut c_void,
    mem_cb: *const c_void,
) -> i32 {
    // SAFETY: forwarded directly to `victory_gpu::fidelityfx::hle_create_context`
    // which validates pointers and translates D3D12.X backend handles.
    unsafe { victory_gpu::fidelityfx::hle_create_context(context, desc, mem_cb) }
}

#[allow(non_snake_case)]
unsafe extern "system" fn ffxDestroyContext(
    context: *mut *mut c_void,
    mem_cb: *const c_void,
) -> i32 {
    // SAFETY: forwarded directly to `victory_gpu::fidelityfx::hle_destroy_context`.
    unsafe { victory_gpu::fidelityfx::hle_destroy_context(context, mem_cb) }
}

#[allow(non_snake_case)]
unsafe extern "system" fn ffxConfigure(
    context: *mut *mut c_void,
    desc: *const c_void,
) -> i32 {
    // SAFETY: forwarded directly to `victory_gpu::fidelityfx::hle_configure`.
    unsafe { victory_gpu::fidelityfx::hle_configure(context, desc) }
}

#[allow(non_snake_case)]
unsafe extern "system" fn ffxQuery(
    context: *mut *mut c_void,
    desc: *mut c_void,
) -> i32 {
    // SAFETY: forwarded directly to `victory_gpu::fidelityfx::hle_query`.
    unsafe { victory_gpu::fidelityfx::hle_query(context, desc) }
}

#[allow(non_snake_case)]
unsafe extern "system" fn ffxDispatch(
    context: *mut *mut c_void,
    desc: *const c_void,
) -> i32 {
    // SAFETY: forwarded directly to `victory_gpu::fidelityfx::hle_dispatch`.
    unsafe { victory_gpu::fidelityfx::hle_dispatch(context, desc) }
}

pub(crate) fn module() -> HleModule {
    tracing::info!(
        preferred = %victory_gpu::fidelityfx::hle_preferred_label(),
        "[ffx-hle] registering HLE hook for amd_fidelityfx_loader_xbox.dll"
    );
    HleModule {
        name: "fidelityfx",
        dlls: &["amd_fidelityfx_loader_xbox.dll"],
        exports: vec![
            hle_export!(ffxCreateContext),
            hle_export!(ffxDestroyContext),
            hle_export!(ffxConfigure),
            hle_export!(ffxQuery),
            hle_export!(ffxDispatch),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_serves_xbox_fidelityfx_loader_with_all_five_exports() {
        let m = module();
        assert!(m.serves("amd_fidelityfx_loader_xbox.dll"));
        assert!(m.serves("AMD_FIDELITYFX_LOADER_XBOX.DLL"));
        assert!(!m.serves("amd_fidelityfx_loader_dx12.dll"));
        let names: Vec<&str> = m.exports.iter().map(|e| e.name).collect();
        assert_eq!(
            names,
            vec![
                "ffxCreateContext",
                "ffxDestroyContext",
                "ffxConfigure",
                "ffxQuery",
                "ffxDispatch",
            ]
        );
    }
}
