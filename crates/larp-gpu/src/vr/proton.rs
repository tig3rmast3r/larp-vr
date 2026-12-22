//! Headsets under Proton (Linux). The headset's software (WiVRn, Monado, SteamVR) runs outside
//! Wine and is reached through Proton's bridge, `wineopenxr.dll`, which is itself an OpenXR
//! runtime with `XR_KHR_D3D12_enable`.
//!
//! The bridge can only share images with a Vulkan device made with the extensions the headset's
//! software asks for. DXVK and vkd3d-proton read those from the registry when the DXGI factory
//! and the device are made. Proton's own script fills them in for a game started by Steam, not
//! for one started by umu-launcher, another launcher or Wine itself. [`prepare`] does it here,
//! the way Proton does, before the first device. Nothing in this file runs on Windows.

use std::ptr;
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, REG_CREATED_NEW_KEY, REG_DWORD, REG_OPTION_VOLATILE,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegGetValueW,
    RegSetKeyValueW,
};
use windows_sys::core::{PCWSTR, w};

use super::openxr::{PfnGetInstanceProcAddr, XrResult, xr_make_version, xr_succeeded};
use super::vr_log;

pub(super) const BRIDGE: &str = "wineopenxr.dll";

/// Proton keeps the extensions below the first key, GE-Proton below the second. `state` (1: the
/// answer is there) is below the first in both.
const KEYS: [PCWSTR; 2] = [w!("Software\\Wine\\VR"), w!("Software\\Wine\\XR")];
const STATE: PCWSTR = w!("state");
const DEVICE_EXTENSIONS: PCWSTR = w!("openxr_vulkan_device_extensions");
/// Marks a key that was not there before [`prepare`] made it.
const OURS: PCWSTR = w!("larp_vr");

/// With a headset the answer comes at once. WiVRn without one answers when it connects, which
/// the title does not wait for.
const ANSWER_WITHIN: Duration = Duration::from_secs(5);

/// Whether the device is made for the headset; unset on Windows and with `LARP_VR` off.
static READY: OnceLock<Result<(), &'static str>> = OnceLock::new();
/// Whether [`forget_keys`] ran. Held while keys are made or deleted.
static FORGOTTEN: Mutex<bool> = Mutex::new(false);

/// Call before the first DXGI factory or D3D12 device of the process. Does nothing on Windows
/// or with `LARP_VR` off.
pub fn prepare() {
    if !enabled() || !super::active() {
        return;
    }
    READY.get_or_init(|| {
        let start = Instant::now();
        let ready = ask();
        match ready {
            Ok(()) => vr_log(&format!(
                "vr: Proton: the headset's software answered ({} ms)",
                start.elapsed().as_millis()
            )),
            Err(e) => {
                vr_log(&format!("vr: Proton: {e}"));
                tracing::warn!("vr: Proton: {e}");
            }
        }
        ready
    });
}

fn requested(flag: Option<&str>, loader: Option<&str>) -> bool {
    flag == Some("1") && loader.is_none_or(|path| path.trim().is_empty())
}

pub(super) fn enabled() -> bool {
    requested(
        std::env::var("LARP_PROTON_XR").ok().as_deref(),
        std::env::var("LARP_OPENXR_LOADER").ok().as_deref(),
    ) && crate::vendor::supports_proton_xr()
}

#[test]
fn proton_requires_opt_in_and_respects_loader_override() {
    assert!(!requested(None, None));
    assert!(!requested(Some("0"), None));
    assert!(!requested(Some("1"), Some("custom.dll")));
    assert!(requested(Some("1"), Some(" ")));
    assert!(requested(Some("1"), None));
}

fn has_extensions() -> bool {
    KEYS.iter().any(|&key| {
        let mut bytes = 0u32;
        // SAFETY: only the size is asked for.
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key,
                DEVICE_EXTENSIONS,
                RRF_RT_REG_SZ,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut bytes,
            )
        };
        r == 0 && bytes > 2 // more than the closing zero
    })
}

fn number(key: PCWSTR, name: PCWSTR) -> Option<u32> {
    let (mut value, mut bytes) = (0u32, 4u32);
    // SAFETY: `value` is as large as `bytes` says.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            (&raw mut value).cast(),
            &mut bytes,
        )
    };
    (r == 0).then_some(value)
}

fn set_number(key: PCWSTR, name: PCWSTR, value: u32) -> bool {
    // SAFETY: four bytes of a local.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            REG_DWORD,
            (&raw const value).cast(),
            4,
        ) == 0
    }
}

/// Makes `key`, unless it is there, for as long as the Wine server runs.
fn make_key(key: PCWSTR) -> bool {
    let mut handle: HKEY = ptr::null_mut();
    let mut made = 0u32;
    // SAFETY: plain calls with locals; the handle is closed here.
    unsafe {
        let r = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            key,
            0,
            ptr::null(),
            REG_OPTION_VOLATILE,
            KEY_ALL_ACCESS,
            ptr::null(),
            &mut handle,
            &mut made,
        );
        if r != 0 {
            return false;
        }
        RegCloseKey(handle);
    }
    made != REG_CREATED_NEW_KEY || set_number(key, OURS, std::process::id())
}

fn delete_ours() {
    for key in KEYS {
        if number(key, OURS) == Some(std::process::id()) {
            // SAFETY: a key made by `make_key`, with none below it.
            unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, key) };
        }
    }
}

fn load_bridge() -> Result<HMODULE, &'static str> {
    // SAFETY: Proton's own library.
    let module = unsafe { LoadLibraryW(w!("wineopenxr.dll")) };
    if module.is_null() {
        return Err("this Wine has no wineopenxr.dll; use GE-Proton or Proton");
    }
    Ok(module)
}

fn ask() -> Result<(), &'static str> {
    {
        let _guard = FORGOTTEN.lock().unwrap_or_else(|e| e.into_inner());
        // Existing keys may belong to another program sharing this prefix.
        if number(KEYS[0], STATE) == Some(1) && has_extensions() {
            return Ok(()); // Proton's script asked already
        }
        // Stays loaded: the title's device uses what it answers.
        let bridge = load_bridge()?;
        // SAFETY: `BOOL CDECL wineopenxr_init_registry(void)`, the export Proton's script calls.
        let init: unsafe extern "C" fn() -> i32 = unsafe {
            let Some(f) = GetProcAddress(bridge, c"wineopenxr_init_registry".as_ptr().cast())
            else {
                return Err("this wineopenxr.dll has no wineopenxr_init_registry");
            };
            std::mem::transmute(f)
        };
        if !KEYS.into_iter().all(make_key) {
            delete_ours();
            return Err("cannot make the registry keys for the headset");
        }
        let (tell, answer) = mpsc::channel();
        std::thread::spawn(move || {
            // SAFETY: as above.
            unsafe { init() };
            let _ = tell.send(());
            // Answered after the keys were deleted: what it wrote goes too.
            if *FORGOTTEN.lock().unwrap_or_else(|e| e.into_inner()) {
                delete_ours();
            }
        });
        let answered = answer.recv_timeout(ANSWER_WITHIN).is_ok();
        // Also without an answer: DXVK and vkd3d-proton would wait for this one.
        set_number(KEYS[0], STATE, 1);
        if !answered {
            return Err("no headset is connected; connect it, then start the game again");
        }
    }
    if !has_extensions() {
        return Err("no headset software answers; start WiVRn, Monado or SteamVR before the game");
    }
    Ok(())
}

/// Deletes the keys [`prepare`] made, once the device and swap chain exist: the next program in
/// this prefix may run without the headset.
pub(super) fn forget_keys() {
    if READY.get().is_some() {
        *FORGOTTEN.lock().unwrap_or_else(|e| e.into_inner()) = true;
        delete_ours();
    }
}

#[repr(C)]
struct NegotiateLoaderInfo {
    ty: i32,
    version: u32,
    size: usize,
    min_interface: u32,
    max_interface: u32,
    min_api: u64,
    max_api: u64,
}

#[repr(C)]
struct NegotiateRuntimeRequest {
    ty: i32,
    version: u32,
    size: usize,
    interface: u32,
    api: u64,
    get_proc: Option<PfnGetInstanceProcAddr>,
}

/// The bridge and its `xrGetInstanceProcAddr`, used without an OpenXR loader: the loader would
/// look for a manifest that only Proton's script puts in the prefix, or read `XR_RUNTIME_JSON`,
/// which names a Linux file for the software on the other side.
pub(super) fn runtime() -> Result<(HMODULE, PfnGetInstanceProcAddr), String> {
    READY
        .get()
        .copied()
        .unwrap_or(Err("the graphics device was not made for a headset"))?;
    let module = load_bridge()?;
    // SAFETY: the OpenXR loader's handshake with a runtime, with its structures.
    unsafe {
        let Some(f) = GetProcAddress(module, c"xrNegotiateLoaderRuntimeInterface".as_ptr().cast())
        else {
            windows_sys::Win32::Foundation::FreeLibrary(module);
            return Err(format!("{BRIDGE} has no xrNegotiateLoaderRuntimeInterface"));
        };
        let negotiate: unsafe extern "system" fn(
            *const NegotiateLoaderInfo,
            *mut NegotiateRuntimeRequest,
        ) -> XrResult = std::mem::transmute(f);
        let info = NegotiateLoaderInfo {
            ty: 1,
            version: 1,
            size: size_of::<NegotiateLoaderInfo>(),
            min_interface: 1,
            max_interface: 1,
            min_api: xr_make_version(1, 0, 0),
            max_api: xr_make_version(1, 0x3ff, 0xfff),
        };
        let mut request = NegotiateRuntimeRequest {
            ty: 3,
            version: 1,
            size: size_of::<NegotiateRuntimeRequest>(),
            interface: 0,
            api: 0,
            get_proc: None,
        };
        let r = negotiate(&info, &mut request);
        match request.get_proc {
            Some(get_proc) if xr_succeeded(r) => Ok((module, get_proc)),
            _ => {
                windows_sys::Win32::Foundation::FreeLibrary(module);
                Err(format!(
                    "{BRIDGE} refused the OpenXR handshake (XrResult={r})"
                ))
            }
        }
    }
}
