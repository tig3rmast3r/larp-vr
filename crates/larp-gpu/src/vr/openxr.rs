//! Dynamic OpenXR 1.0 + `XR_KHR_D3D12_enable` runtime loader and session driver.
//!
//! Nothing of OpenXR is statically linked: `openxr_loader.dll` is loaded at runtime
//! (from `LARP_OPENXR_LOADER`, beside `larp.exe`, the system search path, or SteamVR's
//! default install directory), mirroring how `crate::dlss` and `crate::ffx` load their
//! vendor runtimes. When `LARP_VR` is off or no headset is connected, the rest of `larp`
//! is completely unaffected.

#![allow(non_camel_case_types, non_snake_case, dead_code)]

use std::ffi::{CStr, CString, OsStr, c_char, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL;
use windows::Win32::Graphics::Direct3D12::{ID3D12CommandQueue, ID3D12Device, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R10G10B10A2_UNORM,
};
use windows::core::Interface;
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE, LUID};
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetProcAddress, LoadLibraryW};

// ---------------------------------------------------------------------------
// OpenXR 1.0 C ABI types & constants
// ---------------------------------------------------------------------------

pub type XrResult = i32;
pub type XrFlags64 = u64;
pub type XrTime = i64;
pub type XrDuration = i64;
pub type XrBool32 = u32;
pub type XrInstance = u64;
pub type XrSystemId = u64;
pub type XrSession = u64;
pub type XrSpace = u64;
pub type XrSwapchain = u64;

pub const XR_NULL_HANDLE: u64 = 0;
pub const XR_NULL_SYSTEM_ID: u64 = 0;
pub const XR_FALSE: XrBool32 = 0;
pub const XR_TRUE: XrBool32 = 1;
pub const XR_INFINITE_DURATION: XrDuration = 0x7fff_ffff_ffff_ffff;

pub const XR_SUCCESS: XrResult = 0;
pub const XR_EVENT_UNAVAILABLE: XrResult = 4;
pub const XR_SESSION_LOSS_PENDING: XrResult = 3;
pub const XR_FRAME_DISCARDED: XrResult = 9;

#[inline]
pub fn xr_succeeded(r: XrResult) -> bool {
    r >= 0
}

pub const fn xr_make_version(major: u16, minor: u16, patch: u32) -> u64 {
    ((major as u64 & 0xffff) << 48) | ((minor as u64 & 0xffff) << 32) | (patch as u64 & 0xffff_ffff)
}

pub const XR_CURRENT_API_VERSION: u64 = xr_make_version(1, 0, 34);

type XrActionSet = u64;
type XrAction = u64;
type XrPath = u64;
const XR_NULL_PATH: XrPath = 0;

// XrStructureType values (Khronos OpenXR 1.0 spec)
const XR_TYPE_INSTANCE_CREATE_INFO: i32 = 3;
const XR_TYPE_SYSTEM_GET_INFO: i32 = 4;
const XR_TYPE_SESSION_CREATE_INFO: i32 = 8;
const XR_TYPE_SWAPCHAIN_CREATE_INFO: i32 = 9;
const XR_TYPE_REFERENCE_SPACE_CREATE_INFO: i32 = 37;
const XR_TYPE_ACTION_SPACE_CREATE_INFO: i32 = 38;
const XR_TYPE_VIEW_CONFIGURATION_VIEW: i32 = 41;
const XR_TYPE_SPACE_LOCATION: i32 = 42;
const XR_TYPE_EVENT_DATA_BUFFER: i32 = 16;
const XR_TYPE_EVENT_DATA_INSTANCE_LOSS_PENDING: i32 = 17;
const XR_TYPE_EVENT_DATA_SESSION_STATE_CHANGED: i32 = 18;
const XR_TYPE_EVENT_DATA_REFERENCE_SPACE_CHANGE_PENDING: i32 = 40;
const XR_TYPE_SESSION_BEGIN_INFO: i32 = 10;
const XR_TYPE_FRAME_WAIT_INFO: i32 = 33;
const XR_TYPE_FRAME_STATE: i32 = 44;
const XR_TYPE_FRAME_BEGIN_INFO: i32 = 46;
const XR_TYPE_FRAME_END_INFO: i32 = 12;
const XR_TYPE_VIEW_LOCATE_INFO: i32 = 6;
const XR_TYPE_VIEW_STATE: i32 = 11;
const XR_TYPE_VIEW: i32 = 7;
const XR_TYPE_SWAPCHAIN_IMAGE_ACQUIRE_INFO: i32 = 55;
const XR_TYPE_SWAPCHAIN_IMAGE_WAIT_INFO: i32 = 56;
const XR_TYPE_SWAPCHAIN_IMAGE_RELEASE_INFO: i32 = 57;
const XR_TYPE_COMPOSITION_LAYER_PROJECTION: i32 = 35;
const XR_TYPE_COMPOSITION_LAYER_PROJECTION_VIEW: i32 = 48;
const XR_TYPE_ACTION_STATE_BOOLEAN: i32 = 23;
const XR_TYPE_ACTION_STATE_FLOAT: i32 = 24;
const XR_TYPE_ACTION_STATE_VECTOR2F: i32 = 25;
const XR_TYPE_HAPTIC_VIBRATION: i32 = 13;
const XR_TYPE_ACTION_SET_CREATE_INFO: i32 = 28;
const XR_TYPE_ACTION_CREATE_INFO: i32 = 29;
const XR_TYPE_INTERACTION_PROFILE_SUGGESTED_BINDING: i32 = 51;
const XR_TYPE_ACTION_STATE_GET_INFO: i32 = 58;
const XR_TYPE_HAPTIC_ACTION_INFO: i32 = 59;
const XR_TYPE_SESSION_ACTION_SETS_ATTACH_INFO: i32 = 60;
const XR_TYPE_ACTIONS_SYNC_INFO: i32 = 61;

const XR_ACTION_TYPE_BOOLEAN_INPUT: i32 = 1;
const XR_ACTION_TYPE_FLOAT_INPUT: i32 = 2;
const XR_ACTION_TYPE_VECTOR2F_INPUT: i32 = 3;
const XR_ACTION_TYPE_POSE_INPUT: i32 = 4;
const XR_ACTION_TYPE_VIBRATION_OUTPUT: i32 = 100;
const XR_FREQUENCY_UNSPECIFIED: f32 = 0.0;

// XR_KHR_D3D12_enable structure types
const XR_TYPE_GRAPHICS_BINDING_D3D12_KHR: i32 = 1000028000;
const XR_TYPE_SWAPCHAIN_IMAGE_D3D12_KHR: i32 = 1000028001;
const XR_TYPE_GRAPHICS_REQUIREMENTS_D3D12_KHR: i32 = 1000028002;

// Enums
const XR_FORM_FACTOR_HEAD_MOUNTED_DISPLAY: i32 = 1;
const XR_VIEW_CONFIGURATION_TYPE_PRIMARY_STEREO: i32 = 2;
const XR_REFERENCE_SPACE_TYPE_LOCAL: i32 = 2;
const XR_ENVIRONMENT_BLEND_MODE_OPAQUE: i32 = 1;

const XR_SESSION_STATE_UNKNOWN: i32 = 0;
const XR_SESSION_STATE_IDLE: i32 = 1;
const XR_SESSION_STATE_READY: i32 = 2;
const XR_SESSION_STATE_SYNCHRONIZED: i32 = 3;
const XR_SESSION_STATE_VISIBLE: i32 = 4;
const XR_SESSION_STATE_FOCUSED: i32 = 5;
const XR_SESSION_STATE_STOPPING: i32 = 6;
const XR_SESSION_STATE_LOSS_PENDING: i32 = 7;
const XR_SESSION_STATE_EXITING: i32 = 8;

const XR_SWAPCHAIN_USAGE_COLOR_ATTACHMENT_BIT: XrFlags64 = 0x0000_0001;
const XR_SWAPCHAIN_USAGE_SAMPLED_BIT: XrFlags64 = 0x0000_0020;
const XR_SWAPCHAIN_USAGE_UNORDERED_ACCESS_BIT: XrFlags64 = 0x0000_0040;
const XR_SWAPCHAIN_USAGE_TRANSFER_DST_BIT: XrFlags64 = 0x0000_0010;

const XR_VIEW_STATE_ORIENTATION_VALID_BIT: XrFlags64 = 0x0000_0001;
const XR_VIEW_STATE_POSITION_VALID_BIT: XrFlags64 = 0x0000_0002;
const XR_SPACE_LOCATION_ORIENTATION_VALID_BIT: XrFlags64 = 0x0000_0001;
const XR_SPACE_LOCATION_POSITION_VALID_BIT: XrFlags64 = 0x0000_0002;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct XrQuaternionf {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

impl XrQuaternionf {
    pub const IDENTITY: Self = Self { x: 0.0, y: 0.0, z: 0.0, w: 1.0 };
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct XrVector3f {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct XrPosef {
    pub orientation: XrQuaternionf,
    pub position: XrVector3f,
}

impl XrPosef {
    pub const IDENTITY: Self = Self { orientation: XrQuaternionf::IDENTITY, position: XrVector3f { x: 0.0, y: 0.0, z: 0.0 } };
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct XrFovf {
    pub angleLeft: f32,
    pub angleRight: f32,
    pub angleUp: f32,
    pub angleDown: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct XrOffset2Di {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct XrExtent2Di {
    pub width: i32,
    pub height: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct XrRect2Di {
    pub offset: XrOffset2Di,
    pub extent: XrExtent2Di,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XrApplicationInfo {
    applicationName: [c_char; 128],
    applicationVersion: u32,
    engineName: [c_char; 128],
    engineVersion: u32,
    apiVersion: u64,
}

#[repr(C)]
struct XrInstanceCreateInfo {
    ty: i32,
    next: *const c_void,
    createFlags: XrFlags64,
    applicationInfo: XrApplicationInfo,
    enabledApiLayerCount: u32,
    enabledApiLayerNames: *const *const c_char,
    enabledExtensionCount: u32,
    enabledExtensionNames: *const *const c_char,
}

#[repr(C)]
struct XrSystemGetInfo {
    ty: i32,
    next: *const c_void,
    formFactor: i32,
}

#[repr(C)]
struct XrGraphicsRequirementsD3D12KHR {
    ty: i32,
    next: *mut c_void,
    adapterLuid: LUID,
    minFeatureLevel: D3D_FEATURE_LEVEL,
}

#[repr(C)]
struct XrGraphicsBindingD3D12KHR {
    ty: i32,
    next: *const c_void,
    device: *mut c_void,
    queue: *mut c_void,
}

#[repr(C)]
struct XrSessionCreateInfo {
    ty: i32,
    next: *const c_void,
    createFlags: XrFlags64,
    systemId: XrSystemId,
}

#[repr(C)]
struct XrReferenceSpaceCreateInfo {
    ty: i32,
    next: *const c_void,
    referenceSpaceType: i32,
    poseInReferenceSpace: XrPosef,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XrViewConfigurationView {
    ty: i32,
    next: *mut c_void,
    recommendedImageRectWidth: u32,
    maxImageRectWidth: u32,
    recommendedImageRectHeight: u32,
    maxImageRectHeight: u32,
    recommendedSwapchainSampleCount: u32,
    maxSwapchainSampleCount: u32,
}

#[repr(C)]
struct XrSwapchainCreateInfo {
    ty: i32,
    next: *const c_void,
    createFlags: XrFlags64,
    usageFlags: XrFlags64,
    format: i64,
    sampleCount: u32,
    width: u32,
    height: u32,
    faceCount: u32,
    arraySize: u32,
    mipCount: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XrSwapchainImageD3D12KHR {
    ty: i32,
    next: *mut c_void,
    texture: *mut c_void,
}

#[repr(C)]
struct XrEventDataBuffer {
    ty: i32,
    next: *const c_void,
    varying: [u8; 4000],
}

#[repr(C)]
struct XrEventDataSessionStateChanged {
    ty: i32,
    next: *const c_void,
    session: XrSession,
    state: i32,
    time: XrTime,
}

#[repr(C)]
struct XrEventDataReferenceSpaceChangePending {
    ty: i32,
    next: *const c_void,
    session: XrSession,
    referenceSpaceType: i32,
    changeTime: XrTime,
    poseValid: XrBool32,
    poseInPreviousSpace: XrPosef,
}

/// OpenXR announces changes ahead of time. Only LOCAL affects our projection space.
#[derive(Default)]
struct LocalChanges(Vec<XrTime>);

impl LocalChanges {
    fn schedule(&mut self, active_session: bool, space: i32, at: XrTime) -> bool {
        if !active_session || space != XR_REFERENCE_SPACE_TYPE_LOCAL {
            return false;
        }
        self.0.push(at);
        true
    }

    fn prepare_views(&self, display_time: XrTime, cache: &mut Option<([XrView; 2], std::time::Instant)>) -> bool {
        let due = self.0.iter().any(|&at| at <= display_time);
        if due {
            // Cached views are relative to the old origin, even on a partial tracking dropout.
            *cache = None;
        }
        due
    }

    fn acknowledge(&mut self, display_time: XrTime) {
        self.0.retain(|&at| at > display_time);
    }
}

#[repr(C)]
struct XrSessionBeginInfo {
    ty: i32,
    next: *const c_void,
    primaryViewConfigurationType: i32,
}

#[repr(C)]
struct XrFrameWaitInfo {
    ty: i32,
    next: *const c_void,
}

#[repr(C)]
struct XrFrameState {
    ty: i32,
    next: *mut c_void,
    predictedDisplayTime: XrTime,
    predictedDisplayPeriod: XrDuration,
    shouldRender: XrBool32,
}

#[repr(C)]
struct XrFrameBeginInfo {
    ty: i32,
    next: *const c_void,
}

#[repr(C)]
struct XrViewLocateInfo {
    ty: i32,
    next: *const c_void,
    viewConfigurationType: i32,
    displayTime: XrTime,
    space: XrSpace,
}

#[repr(C)]
struct XrViewState {
    ty: i32,
    next: *mut c_void,
    viewStateFlags: XrFlags64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct XrView {
    pub ty: i32,
    pub next: *mut c_void,
    pub pose: XrPosef,
    pub fov: XrFovf,
}

impl Default for XrView {
    fn default() -> Self {
        Self { ty: XR_TYPE_VIEW, next: ptr::null_mut(), pose: XrPosef::IDENTITY, fov: XrFovf::default() }
    }
}

#[repr(C)]
struct XrSwapchainImageAcquireInfo {
    ty: i32,
    next: *const c_void,
}

#[repr(C)]
struct XrSwapchainImageWaitInfo {
    ty: i32,
    next: *const c_void,
    timeout: XrDuration,
}

#[repr(C)]
struct XrSwapchainImageReleaseInfo {
    ty: i32,
    next: *const c_void,
}

#[repr(C)]
struct XrSwapchainSubImage {
    swapchain: XrSwapchain,
    imageRect: XrRect2Di,
    imageArrayIndex: u32,
}

#[repr(C)]
struct XrCompositionLayerProjectionView {
    ty: i32,
    next: *const c_void,
    pose: XrPosef,
    fov: XrFovf,
    subImage: XrSwapchainSubImage,
}

#[repr(C)]
struct XrCompositionLayerBaseHeader {
    ty: i32,
    next: *const c_void,
    layerFlags: XrFlags64,
    space: XrSpace,
}

#[repr(C)]
struct XrCompositionLayerProjection {
    ty: i32,
    next: *const c_void,
    layerFlags: XrFlags64,
    space: XrSpace,
    viewCount: u32,
    views: *const XrCompositionLayerProjectionView,
}

const XR_TYPE_COMPOSITION_LAYER_QUAD: i32 = 36;
const XR_COMPOSITION_LAYER_BLEND_TEXTURE_SOURCE_ALPHA_BIT: XrFlags64 = 2;
const XR_EYE_VISIBILITY_BOTH: i32 = 0;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct XrExtent2Df {
    width: f32,
    height: f32,
}

#[repr(C)]
struct XrCompositionLayerQuad {
    ty: i32,
    next: *const c_void,
    layerFlags: XrFlags64,
    space: XrSpace,
    eyeVisibility: i32,
    subImage: XrSwapchainSubImage,
    pose: XrPosef,
    size: XrExtent2Df,
}

#[repr(C)]
struct XrFrameEndInfo {
    ty: i32,
    next: *const c_void,
    displayTime: XrTime,
    environmentBlendMode: i32,
    layerCount: u32,
    layers: *const *const XrCompositionLayerBaseHeader,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct XrVector2f {
    x: f32,
    y: f32,
}

#[repr(C)]
struct XrActionSetCreateInfo {
    ty: i32,
    next: *const c_void,
    actionSetName: [c_char; 64],
    localizedActionSetName: [c_char; 128],
    priority: u32,
}

#[repr(C)]
struct XrActionCreateInfo {
    ty: i32,
    next: *const c_void,
    actionName: [c_char; 64],
    actionType: i32,
    countSubactionPaths: u32,
    subactionPaths: *const XrPath,
    localizedActionName: [c_char; 128],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XrActionSuggestedBinding {
    action: XrAction,
    binding: XrPath,
}

#[repr(C)]
struct XrInteractionProfileSuggestedBinding {
    ty: i32,
    next: *const c_void,
    interactionProfile: XrPath,
    countSuggestedBindings: u32,
    suggestedBindings: *const XrActionSuggestedBinding,
}

#[repr(C)]
struct XrSessionActionSetsAttachInfo {
    ty: i32,
    next: *const c_void,
    countActionSets: u32,
    actionSets: *const XrActionSet,
}

#[repr(C)]
struct XrActiveActionSet {
    actionSet: XrActionSet,
    subactionPath: XrPath,
}

#[repr(C)]
struct XrActionsSyncInfo {
    ty: i32,
    next: *const c_void,
    countActiveActionSets: u32,
    activeActionSets: *const XrActiveActionSet,
}

#[repr(C)]
struct XrActionStateGetInfo {
    ty: i32,
    next: *const c_void,
    action: XrAction,
    subactionPath: XrPath,
}

#[repr(C)]
struct XrActionStateBoolean {
    ty: i32,
    next: *mut c_void,
    currentState: XrBool32,
    changedSinceLastSync: XrBool32,
    lastChangeTime: XrTime,
    isActive: XrBool32,
}

#[repr(C)]
struct XrActionStateFloat {
    ty: i32,
    next: *mut c_void,
    currentState: f32,
    changedSinceLastSync: XrBool32,
    lastChangeTime: XrTime,
    isActive: XrBool32,
}

#[repr(C)]
struct XrActionStateVector2f {
    ty: i32,
    next: *mut c_void,
    currentState: XrVector2f,
    changedSinceLastSync: XrBool32,
    lastChangeTime: XrTime,
    isActive: XrBool32,
}

#[repr(C)]
struct XrActionSpaceCreateInfo {
    ty: i32,
    next: *const c_void,
    action: XrAction,
    subactionPath: XrPath,
    poseInActionSpace: XrPosef,
}

#[repr(C)]
struct XrSpaceLocation {
    ty: i32,
    next: *mut c_void,
    locationFlags: XrFlags64,
    pose: XrPosef,
}

// Function pointer typedefs
type PfnVoid = unsafe extern "system" fn();
pub(super) type PfnGetInstanceProcAddr = unsafe extern "system" fn(XrInstance, *const c_char, *mut Option<PfnVoid>) -> XrResult;
type PfnCreateInstance = unsafe extern "system" fn(*const XrInstanceCreateInfo, *mut XrInstance) -> XrResult;
type PfnDestroyInstance = unsafe extern "system" fn(XrInstance) -> XrResult;
type PfnGetSystem = unsafe extern "system" fn(XrInstance, *const XrSystemGetInfo, *mut XrSystemId) -> XrResult;
type PfnGetD3D12GraphicsRequirementsKHR =
    unsafe extern "system" fn(XrInstance, XrSystemId, *mut XrGraphicsRequirementsD3D12KHR) -> XrResult;
type PfnCreateSession = unsafe extern "system" fn(XrInstance, *const XrSessionCreateInfo, *mut XrSession) -> XrResult;
type PfnDestroySession = unsafe extern "system" fn(XrSession) -> XrResult;
type PfnCreateReferenceSpace = unsafe extern "system" fn(XrSession, *const XrReferenceSpaceCreateInfo, *mut XrSpace) -> XrResult;
type PfnDestroySpace = unsafe extern "system" fn(XrSpace) -> XrResult;
type PfnEnumerateViewConfigurationViews =
    unsafe extern "system" fn(XrInstance, XrSystemId, i32, u32, *mut u32, *mut XrViewConfigurationView) -> XrResult;
type PfnEnumerateSwapchainFormats = unsafe extern "system" fn(XrSession, u32, *mut u32, *mut i64) -> XrResult;
type PfnCreateSwapchain = unsafe extern "system" fn(XrSession, *const XrSwapchainCreateInfo, *mut XrSwapchain) -> XrResult;
type PfnDestroySwapchain = unsafe extern "system" fn(XrSwapchain) -> XrResult;
type PfnEnumerateSwapchainImages = unsafe extern "system" fn(XrSwapchain, u32, *mut u32, *mut XrSwapchainImageD3D12KHR) -> XrResult;
type PfnPollEvent = unsafe extern "system" fn(XrInstance, *mut XrEventDataBuffer) -> XrResult;
type PfnBeginSession = unsafe extern "system" fn(XrSession, *const XrSessionBeginInfo) -> XrResult;
type PfnEndSession = unsafe extern "system" fn(XrSession) -> XrResult;
type PfnWaitFrame = unsafe extern "system" fn(XrSession, *const XrFrameWaitInfo, *mut XrFrameState) -> XrResult;
// The session owner still begins/ends frames and owns every GPU resource.
// Only xrWaitFrame runs here. One request is always collected before the
// next, including when the runtime decides not to render.
type Timing = (XrResult, XrTime, XrDuration, XrBool32);

fn wait_once(wait: PfnWaitFrame, session: XrSession) -> Timing {
    let info = XrFrameWaitInfo { ty: XR_TYPE_FRAME_WAIT_INFO, next: ptr::null() };
    let mut state = XrFrameState {
        ty: XR_TYPE_FRAME_STATE, next: ptr::null_mut(), predictedDisplayTime: 0,
        predictedDisplayPeriod: 0, shouldRender: XR_FALSE,
    };
    let result = unsafe { wait(session, &info, &mut state) };
    (result, state.predictedDisplayTime, state.predictedDisplayPeriod, state.shouldRender)
}

pub(super) struct FrameWaiter {
    requests: Option<std::sync::mpsc::SyncSender<(PfnWaitFrame, XrSession)>>,
    results: std::sync::mpsc::Receiver<Timing>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl FrameWaiter {
    pub(super) fn new() -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let (done, results) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::Builder::new().name("xr-wait".into()).spawn(move || {
            while let Ok((wait, session)) = rx.recv() {
                if done.send(wait_once(wait, session)).is_err() { break; }
            }
        }).ok()?;
        Some(Self { requests: Some(tx), results, worker: Some(worker) })
    }

    fn overlap(&mut self, wait: PfnWaitFrame, session: XrSession, mut prepare: impl FnMut() -> bool)
        -> Result<Timing, String>
    {
        use std::sync::mpsc::RecvTimeoutError;
        if self.requests.as_ref().unwrap().send((wait, session)).is_err() {
            return Ok(wait_once(wait, session));
        }
        loop {
            if let Ok(result) = self.results.try_recv() { return Ok(result); }
            if prepare() {
                return self.results.recv().map_err(|_| "OpenXR wait thread exited".to_owned());
            }
            // Wake immediately on a display tick. Never sleep on a GPU fence.
            match self.results.recv_timeout(std::time::Duration::from_micros(500)) {
                Ok(result) => return Ok(result),
                Err(RecvTimeoutError::Timeout) => {}
                Err(_) => return Err("OpenXR wait thread exited".to_owned()),
            }
        }
    }
}

impl Drop for FrameWaiter {
    fn drop(&mut self) {
        self.requests.take();
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

type PfnBeginFrame = unsafe extern "system" fn(XrSession, *const XrFrameBeginInfo) -> XrResult;
type PfnEndFrame = unsafe extern "system" fn(XrSession, *const XrFrameEndInfo) -> XrResult;
type PfnLocateViews =
    unsafe extern "system" fn(XrSession, *const XrViewLocateInfo, *mut XrViewState, u32, *mut u32, *mut XrView) -> XrResult;
type PfnAcquireSwapchainImage = unsafe extern "system" fn(XrSwapchain, *const XrSwapchainImageAcquireInfo, *mut u32) -> XrResult;
type PfnWaitSwapchainImage = unsafe extern "system" fn(XrSwapchain, *const XrSwapchainImageWaitInfo) -> XrResult;
type PfnReleaseSwapchainImage = unsafe extern "system" fn(XrSwapchain, *const XrSwapchainImageReleaseInfo) -> XrResult;
type PfnStringToPath = unsafe extern "system" fn(XrInstance, *const c_char, *mut XrPath) -> XrResult;
type PfnCreateActionSet = unsafe extern "system" fn(XrInstance, *const XrActionSetCreateInfo, *mut XrActionSet) -> XrResult;
type PfnDestroyActionSet = unsafe extern "system" fn(XrActionSet) -> XrResult;
type PfnCreateAction = unsafe extern "system" fn(XrActionSet, *const XrActionCreateInfo, *mut XrAction) -> XrResult;
type PfnSuggestInteractionProfileBindings =
    unsafe extern "system" fn(XrInstance, *const XrInteractionProfileSuggestedBinding) -> XrResult;
type PfnAttachSessionActionSets = unsafe extern "system" fn(XrSession, *const XrSessionActionSetsAttachInfo) -> XrResult;
type PfnSyncActions = unsafe extern "system" fn(XrSession, *const XrActionsSyncInfo) -> XrResult;
type PfnGetActionStateBoolean =
    unsafe extern "system" fn(XrSession, *const XrActionStateGetInfo, *mut XrActionStateBoolean) -> XrResult;
type PfnGetActionStateFloat =
    unsafe extern "system" fn(XrSession, *const XrActionStateGetInfo, *mut XrActionStateFloat) -> XrResult;
type PfnGetActionStateVector2f =
    unsafe extern "system" fn(XrSession, *const XrActionStateGetInfo, *mut XrActionStateVector2f) -> XrResult;
#[repr(C)]
struct XrHapticActionInfo {
    ty: i32,
    next: *const c_void,
    action: XrAction,
    subactionPath: XrPath,
}

#[repr(C)]
struct XrHapticBaseHeader {
    ty: i32,
    next: *const c_void,
}

#[repr(C)]
struct XrHapticVibration {
    ty: i32,
    next: *const c_void,
    duration: XrDuration,
    frequency: f32,
    amplitude: f32,
}

type PfnCreateActionSpace =
    unsafe extern "system" fn(XrSession, *const XrActionSpaceCreateInfo, *mut XrSpace) -> XrResult;
type PfnLocateSpace =
    unsafe extern "system" fn(XrSpace, XrSpace, XrTime, *mut XrSpaceLocation) -> XrResult;
type PfnApplyHapticFeedback =
    unsafe extern "system" fn(XrSession, *const XrHapticActionInfo, *const XrHapticBaseHeader) -> XrResult;
type PfnStopHapticFeedback =
    unsafe extern "system" fn(XrSession, *const XrHapticActionInfo) -> XrResult;

struct Functions {
    destroy_instance: PfnDestroyInstance,
    get_system: PfnGetSystem,
    get_d3d12_reqs: PfnGetD3D12GraphicsRequirementsKHR,
    create_session: PfnCreateSession,
    destroy_session: PfnDestroySession,
    create_reference_space: PfnCreateReferenceSpace,
    destroy_space: PfnDestroySpace,
    enum_view_configs: PfnEnumerateViewConfigurationViews,
    enum_swapchain_formats: PfnEnumerateSwapchainFormats,
    create_swapchain: PfnCreateSwapchain,
    destroy_swapchain: PfnDestroySwapchain,
    enum_swapchain_images: PfnEnumerateSwapchainImages,
    poll_event: PfnPollEvent,
    begin_session: PfnBeginSession,
    end_session: PfnEndSession,
    wait_frame: PfnWaitFrame,
    begin_frame: PfnBeginFrame,
    end_frame: PfnEndFrame,
    locate_views: PfnLocateViews,
    acquire_swapchain_image: PfnAcquireSwapchainImage,
    wait_swapchain_image: PfnWaitSwapchainImage,
    release_swapchain_image: PfnReleaseSwapchainImage,
    string_to_path: PfnStringToPath,
    create_action_set: PfnCreateActionSet,
    destroy_action_set: PfnDestroyActionSet,
    create_action: PfnCreateAction,
    suggest_bindings: PfnSuggestInteractionProfileBindings,
    attach_action_sets: PfnAttachSessionActionSets,
    sync_actions: PfnSyncActions,
    get_bool: PfnGetActionStateBoolean,
    get_float: PfnGetActionStateFloat,
    get_vec2: PfnGetActionStateVector2f,
    create_action_space: PfnCreateActionSpace,
    locate_space: PfnLocateSpace,
    apply_haptic: PfnApplyHapticFeedback,
    stop_haptic: PfnStopHapticFeedback,
}

unsafe fn load_proc<T>(get_proc: PfnGetInstanceProcAddr, instance: XrInstance, name: &CStr) -> Result<T, String> {
    let mut pfn: Option<PfnVoid> = None;
    let r = unsafe { get_proc(instance, name.as_ptr(), &mut pfn) };
    if !xr_succeeded(r) {
        return Err(format!("xrGetInstanceProcAddr({}) failed: {r}", name.to_string_lossy()));
    }
    let Some(f) = pfn else {
        return Err(format!("xrGetInstanceProcAddr({}) returned null", name.to_string_lossy()));
    };
    Ok(unsafe { std::mem::transmute_copy(&f) })
}

fn wide_null(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn exe_dir() -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let len = unsafe { GetModuleFileNameW(ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
    if len == 0 || (len as usize) >= buf.len() {
        return None;
    }
    let path = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
    path.parent().map(PathBuf::from)
}

fn system_loader_directory() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

    let mut buffer = [0u16; 32768];
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    (0 < len && len < buffer.len()).then(|| PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len])))
}

fn openxr_loader_candidates(
    override_path: Option<&str>,
    directory: Option<PathBuf>,
    system: Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = override_path {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }
    if let Some(dir) = directory {
        candidates.push(dir.join("openxr_loader.dll"));
    }
    // A bare filename may resolve to the rejected app-local DLL again.
    if let Some(dir) = system {
        candidates.push(dir.join("openxr_loader.dll"));
    }
    candidates.push(PathBuf::from("openxr_loader.dll"));
    candidates.push(PathBuf::from(
        r"C:\Program Files (x86)\Steam\steamapps\common\SteamVR\bin\win64\openxr_loader.dll",
    ));
    candidates.push(PathBuf::from(r"C:\Program Files\Steam\steamapps\common\SteamVR\bin\win64\openxr_loader.dll"));

    candidates
}

#[cfg(test)]
mod loader_tests {
    use super::*;
    #[test]
    fn standalone_loader_precedes_system_search_and_respects_explicit_override() {
        let root = PathBuf::from(r"C:\VR standalone");
        let local = root.join("openxr_loader.dll");
        let system_dir = PathBuf::from(r"C:\Windows\System32");
        let system = system_dir.join("openxr_loader.dll");
        let search = PathBuf::from("openxr_loader.dll");
        let override_path = r"D:\Custom loader\openxr_loader.dll";
        let paths = openxr_loader_candidates(Some(" "), Some(root.clone()), Some(system_dir.clone()));
        assert_eq!(&paths[..2], &[local.clone(), system.clone()]);
        let paths = openxr_loader_candidates(Some(override_path), Some(root), Some(system_dir));
        assert_eq!(&paths[..4], &[PathBuf::from(override_path), local, system, search.clone()]);
        assert_eq!(openxr_loader_candidates(None, None, None)[0], search);
    }
}

fn load_openxr_library() -> Result<(HMODULE, PathBuf, PfnGetInstanceProcAddr), String> {
    if super::proton::enabled() {
        let (module, get_proc) = super::proton::runtime()?;
        return Ok((module, PathBuf::from(super::proton::BRIDGE), get_proc));
    }
    let override_path = std::env::var("LARP_OPENXR_LOADER").ok();
    let mut tried = Vec::new();
    for path in openxr_loader_candidates(override_path.as_deref(), exe_dir(), system_loader_directory()) {
        let w = wide_null(path.as_os_str());
        let h = unsafe { LoadLibraryW(w.as_ptr()) };
        if !h.is_null() {
            // Reject incomplete app-local loaders before trying the system runtime.
            unsafe {
                if let Some(sym) = GetProcAddress(h, b"xrGetInstanceProcAddr\0".as_ptr()) {
                    let get_proc: PfnGetInstanceProcAddr = std::mem::transmute(sym);
                    return Ok((h, path, get_proc));
                }
                FreeLibrary(h);
            }
            tried.push(format!("{} (missing xrGetInstanceProcAddr)", path.display()));
            continue;
        }
        tried.push(path.display().to_string());
    }
    Err(format!(
        "could not load openxr_loader.dll (tried: {}; set LARP_OPENXR_LOADER to its path)",
        tried.join(", ")
    ))
}

/// One eye's OpenXR swapchain and its D3D12 textures.
pub struct EyeSwapchain {
    handle: XrSwapchain,
    pub width: u32,
    pub height: u32,
    pub format: DXGI_FORMAT,
    /// True if the swapchain was created with `UNORDERED_ACCESS` and can be written directly by CS.
    pub uav_capable: bool,
    pub images: Vec<ID3D12Resource>,
}

/// Information for one OpenXR frame between `begin_frame` and `end_frame`.
pub struct AcquiredFrame {
    pub predicted_display_time: XrTime,
    pub predicted_display_period: XrDuration,
    pub should_render: bool,
    pub views: [XrView; 2],
    pub orientation_valid: bool,
    pub position_valid: bool,
    /// Validity reported by xrLocateViews before substituting a cached pose.
    pub(super) raw_orientation_valid: bool,
    pub(super) raw_position_valid: bool,
    /// First acquired frame in a new LOCAL reference space.
    pub(super) space_changed: bool,
    pub image_indices: [u32; 2],
}

/// Polled VR controller sticks, triggers, grips, face/menu buttons, and 6DoF hand poses.
#[derive(Clone, Copy, Debug, Default)]
pub struct VrControllerState {
    pub active: bool,
    pub left_x: f32,
    pub left_y: f32,
    pub right_x: f32,
    pub right_y: f32,
    pub left_trigger: f32,
    pub right_trigger: f32,
    pub left_grip: bool,
    pub right_grip: bool,
    pub a: bool,
    pub b: bool,
    pub a_touch: bool,
    pub b_touch: bool,
    pub x: bool,
    pub y: bool,
    pub left_stick_click: bool,
    pub right_stick_click: bool,
    pub right_thumbrest: bool,
    pub menu: bool,
    /// Validated left and right grip poses, independent of the right aim ray.
    pub grips: [Option<XrPosef>; 2],
    pub left_pos: XrVector3f,
    pub left_pos_valid: bool,
    pub right_pos: XrVector3f,
    pub right_pos_valid: bool,
    pub right_aim_quat: XrQuaternionf,
    pub right_aim_valid: bool,
    /// Head-local eye gaze tangent `(tx, ty)` (`+X` right, `+Y` up) from `XR_EXT_eye_gaze_interaction`.
    pub eye_gaze_tan: [f32; 2],
    pub eye_gaze_valid: bool,
}

/// Grip and aim poses of both controllers: (pose, position valid, orientation valid).
#[derive(Clone, Copy, Debug)]
pub struct HandPoses {
    pub left_grip: (XrPosef, bool, bool),
    pub left_aim: (XrPosef, bool, bool),
    pub right_grip: (XrPosef, bool, bool),
    pub right_aim: (XrPosef, bool, bool),
}

struct ControllerActions {
    set: XrActionSet,
    left_stick: XrAction,
    right_stick: XrAction,
    left_stick_click: XrAction,
    right_stick_click: XrAction,
    right_thumbrest: XrAction,
    left_trigger: XrAction,
    right_trigger: XrAction,
    left_grip: XrAction,
    right_grip: XrAction,
    btn_a: XrAction,
    btn_b: XrAction,
    btn_a_touch: XrAction,
    btn_b_touch: XrAction,
    btn_x: XrAction,
    btn_y: XrAction,
    btn_menu: XrAction,
    left_pose: XrAction,
    right_pose: XrAction,
    left_space: XrSpace,
    right_space: XrSpace,
    left_pointer: XrAction,
    left_pointer_space: XrSpace,
    glove_pose: XrAction,
    glove_space: XrSpace,
    eye_gaze_pose: XrAction,
    eye_gaze_space: XrSpace,
    left_haptic: XrAction,
    right_haptic: XrAction,
    haptic_active: [bool; 2],
    haptic_last_amp: [f32; 2],
    haptic_last_ms: [u64; 2],
}

/// Live OpenXR D3D12 session.
pub struct OpenXrSession {
    module: HMODULE,
    instance: XrInstance,
    system_id: XrSystemId,
    session: XrSession,
    space: XrSpace,
    view_space: XrSpace,
    fns: Functions,
    actions: Option<ControllerActions>,
    pub eyes: [EyeSwapchain; 2],
    /// Optional lazily-allocated BGRA8 swapchain used to display ViceHook/Kerosene in VR.
    quad: Option<EyeSwapchain>,
    quad_visible: bool,
    quad_aspect: f32,
    pub session_state: i32,
    pub session_running: bool,
    pub exit_requested: bool,
    local_changes: LocalChanges,
    /// Last known-good eye views and when they were captured, used to bridge
    /// brief OpenXR focus/tracking dropouts (< 2 s) without black flashes or pose snaps.
    last_valid_views: Option<([XrView; 2], std::time::Instant)>,
}

// SAFETY: OpenXR handles are thread-safe when synchronized by our mutex in `vr::mod`.
unsafe impl Send for OpenXrSession {}

fn stereo_views(fns: &Functions, instance: XrInstance, system: XrSystemId) -> Result<[XrViewConfigurationView; 2], String> {
    let mut views = [XrViewConfigurationView {
        ty: XR_TYPE_VIEW_CONFIGURATION_VIEW,
        next: ptr::null_mut(),
        recommendedImageRectWidth: 0,
        maxImageRectWidth: 0,
        recommendedImageRectHeight: 0,
        maxImageRectHeight: 0,
        recommendedSwapchainSampleCount: 1,
        maxSwapchainSampleCount: 1,
    }; 2];
    let mut count = 0;
    // SAFETY: PRIMARY_STEREO has two views. The runtime receives the exact
    // array capacity, and both output headers are initialized.
    let r = unsafe {
        (fns.enum_view_configs)(instance, system, XR_VIEW_CONFIGURATION_TYPE_PRIMARY_STEREO,
            views.len() as u32, &mut count, views.as_mut_ptr())
    };
    if !xr_succeeded(r) || count != views.len() as u32 {
        return Err(format!("xrEnumerateViewConfigurationViews failed (XrResult={r}, count={count})"));
    }
    Ok(views)
}

fn common_extent(views: [(u32, u32, u32, u32); 2]) -> Result<(u32, u32), String> {
    // Alternating eyes share one scene buffer. Both recommendations have
    // to fit without exceeding the limits of either view.
    let [(w, h, mw, mh), (x, y, mx, my)] = views;
    let extent = (w.max(x), h.max(y));
    if w.min(x) == 0 || h.min(y) == 0 || extent.0 > mw.min(mx) || extent.1 > mh.min(my) {
        return Err(format!("incompatible OpenXR stereo extents {views:?}"));
    }
    Ok(extent)
}

/// Query the game output before device creation. The normal VR worker starts
/// after the first Present, too late to change the title's render targets.
pub fn recommended_size() -> Result<(u32, u32), String> {
    let (module, instance, system, fns, _) = OpenXrSession::connect()?;
    let views = stereo_views(&fns, instance, system);
    // SAFETY: the query created no session or children. Retire the instance
    // before unloading its function pointers, also on enumeration failure.
    unsafe {
        (fns.destroy_instance)(instance);
        FreeLibrary(module);
    }
    common_extent(views?.map(|v| (
        v.recommendedImageRectWidth, v.recommendedImageRectHeight, v.maxImageRectWidth, v.maxImageRectHeight,
    )))
}

#[cfg(test)]
mod recommended_size_tests {
    use super::common_extent;

    #[test]
    fn one_render_size_for_both_real_eyes() {
        let eye = (2856, 2440, 4096, 4096);
        assert_eq!(common_extent([eye, eye]), Ok((2856, 2440)));
        assert_eq!(common_extent([eye, (2900, 2420, 4096, 4096)]), Ok((2900, 2440)));
        assert!(common_extent([eye, (0, 2440, 4096, 4096)]).is_err());
        assert!(common_extent([eye, (2800, 2440, 2800, 4096)]).is_err());
    }
}

impl OpenXrSession {
    // Both the pre-launch query and the actual session must use the same
    // loader, application identity, extension negotiation and HMD.
    fn connect() -> Result<(HMODULE, XrInstance, XrSystemId, Functions, bool), String> {
        let (module, loaded_path, get_proc) = load_openxr_library()?;
        tracing::info!(path = %loaded_path.display(), "vr: loaded OpenXR loader");

        let create_instance: PfnCreateInstance =
            unsafe { load_proc(get_proc, XR_NULL_HANDLE, c"xrCreateInstance") }.inspect_err(|_| unsafe {
                FreeLibrary(module);
            })?;

        let mut app_info = XrApplicationInfo {
            applicationName: [0; 128],
            applicationVersion: 1,
            engineName: [0; 128],
            engineVersion: 1,
            apiVersion: XR_CURRENT_API_VERSION,
        };
        copy_cstr(&mut app_info.applicationName, b"LarpCity VR");
        copy_cstr(&mut app_info.engineName, b"larp");

        let ext_d3d12 = CString::new("XR_KHR_D3D12_enable").unwrap();
        let ext_eye_gaze = CString::new("XR_EXT_eye_gaze_interaction").unwrap();
        let ext_with_eye = [ext_d3d12.as_ptr(), ext_eye_gaze.as_ptr()];
        let ext_base = [ext_d3d12.as_ptr()];
        let mut instance: XrInstance = XR_NULL_HANDLE;
        let mut eye_gaze_ext = true;
        let ici_eye = XrInstanceCreateInfo {
            ty: XR_TYPE_INSTANCE_CREATE_INFO,
            next: ptr::null(),
            createFlags: 0,
            applicationInfo: app_info,
            enabledApiLayerCount: 0,
            enabledApiLayerNames: ptr::null(),
            enabledExtensionCount: ext_with_eye.len() as u32,
            enabledExtensionNames: ext_with_eye.as_ptr(),
        };
        let mut r = unsafe { create_instance(&ici_eye, &mut instance) };
        if !xr_succeeded(r) || instance == XR_NULL_HANDLE {
            eye_gaze_ext = false;
            instance = XR_NULL_HANDLE;
            let ici = XrInstanceCreateInfo {
                ty: XR_TYPE_INSTANCE_CREATE_INFO,
                next: ptr::null(),
                createFlags: 0,
                applicationInfo: app_info,
                enabledApiLayerCount: 0,
                enabledApiLayerNames: ptr::null(),
                enabledExtensionCount: ext_base.len() as u32,
                enabledExtensionNames: ext_base.as_ptr(),
            };
            r = unsafe { create_instance(&ici, &mut instance) };
        }
        if !xr_succeeded(r) || instance == XR_NULL_HANDLE {
            unsafe { FreeLibrary(module) };
            return Err(format!("xrCreateInstance failed (XrResult={r}); is SteamVR / OpenXR runtime running?"));
        }
        let load_all = || -> Result<Functions, String> {
            unsafe {
                Ok(Functions {
                    destroy_instance: load_proc(get_proc, instance, c"xrDestroyInstance")?,
                    get_system: load_proc(get_proc, instance, c"xrGetSystem")?,
                    get_d3d12_reqs: load_proc(get_proc, instance, c"xrGetD3D12GraphicsRequirementsKHR")?,
                    create_session: load_proc(get_proc, instance, c"xrCreateSession")?,
                    destroy_session: load_proc(get_proc, instance, c"xrDestroySession")?,
                    create_reference_space: load_proc(get_proc, instance, c"xrCreateReferenceSpace")?,
                    destroy_space: load_proc(get_proc, instance, c"xrDestroySpace")?,
                    enum_view_configs: load_proc(get_proc, instance, c"xrEnumerateViewConfigurationViews")?,
                    enum_swapchain_formats: load_proc(get_proc, instance, c"xrEnumerateSwapchainFormats")?,
                    create_swapchain: load_proc(get_proc, instance, c"xrCreateSwapchain")?,
                    destroy_swapchain: load_proc(get_proc, instance, c"xrDestroySwapchain")?,
                    enum_swapchain_images: load_proc(get_proc, instance, c"xrEnumerateSwapchainImages")?,
                    poll_event: load_proc(get_proc, instance, c"xrPollEvent")?,
                    begin_session: load_proc(get_proc, instance, c"xrBeginSession")?,
                    end_session: load_proc(get_proc, instance, c"xrEndSession")?,
                    wait_frame: load_proc(get_proc, instance, c"xrWaitFrame")?,
                    begin_frame: load_proc(get_proc, instance, c"xrBeginFrame")?,
                    end_frame: load_proc(get_proc, instance, c"xrEndFrame")?,
                    locate_views: load_proc(get_proc, instance, c"xrLocateViews")?,
                    acquire_swapchain_image: load_proc(get_proc, instance, c"xrAcquireSwapchainImage")?,
                    wait_swapchain_image: load_proc(get_proc, instance, c"xrWaitSwapchainImage")?,
                    release_swapchain_image: load_proc(get_proc, instance, c"xrReleaseSwapchainImage")?,
                    string_to_path: load_proc(get_proc, instance, c"xrStringToPath")?,
                    create_action_set: load_proc(get_proc, instance, c"xrCreateActionSet")?,
                    destroy_action_set: load_proc(get_proc, instance, c"xrDestroyActionSet")?,
                    create_action: load_proc(get_proc, instance, c"xrCreateAction")?,
                    suggest_bindings: load_proc(get_proc, instance, c"xrSuggestInteractionProfileBindings")?,
                    attach_action_sets: load_proc(get_proc, instance, c"xrAttachSessionActionSets")?,
                    sync_actions: load_proc(get_proc, instance, c"xrSyncActions")?,
                    get_bool: load_proc(get_proc, instance, c"xrGetActionStateBoolean")?,
                    get_float: load_proc(get_proc, instance, c"xrGetActionStateFloat")?,
                    get_vec2: load_proc(get_proc, instance, c"xrGetActionStateVector2f")?,
                    create_action_space: load_proc(get_proc, instance, c"xrCreateActionSpace")?,
                    locate_space: load_proc(get_proc, instance, c"xrLocateSpace")?,
                    apply_haptic: load_proc(get_proc, instance, c"xrApplyHapticFeedback")?,
                    stop_haptic: load_proc(get_proc, instance, c"xrStopHapticFeedback")?,
                })
            }
        };

        let fns = match load_all() {
            Ok(f) => f,
            Err(e) => {
                unsafe {
                    if let Ok(destroy) = load_proc::<PfnDestroyInstance>(get_proc, instance, c"xrDestroyInstance") {
                        destroy(instance);
                    }
                    FreeLibrary(module);
                }
                return Err(e);
            }
        };

        let sgi = XrSystemGetInfo {
            ty: XR_TYPE_SYSTEM_GET_INFO,
            next: ptr::null(),
            formFactor: XR_FORM_FACTOR_HEAD_MOUNTED_DISPLAY,
        };
        let mut system_id: XrSystemId = XR_NULL_SYSTEM_ID;
        let r = unsafe { (fns.get_system)(instance, &sgi, &mut system_id) };
        if !xr_succeeded(r) || system_id == XR_NULL_SYSTEM_ID {
            unsafe {
                (fns.destroy_instance)(instance);
                FreeLibrary(module);
            }
            return Err(format!("xrGetSystem(HMD) failed (XrResult={r}); no VR headset detected"));
        }

        Ok((module, instance, system_id, fns, eye_gaze_ext))
    }

    pub fn new(device: &ID3D12Device, queue: &ID3D12CommandQueue, eye_scale: f32, src_max_dim: u32) -> Result<Self, String> {
        let (module, instance, system_id, fns, eye_gaze_ext) = Self::connect()?;
        if eye_gaze_ext {
            super::vr_log("vr: OpenXR XR_EXT_eye_gaze_interaction enabled (dynamic eye-tracked foveation ready)");
        }
        // OpenXR spec mandates calling xrGetD3D12GraphicsRequirementsKHR before xrCreateSession.
        let mut reqs = XrGraphicsRequirementsD3D12KHR {
            ty: XR_TYPE_GRAPHICS_REQUIREMENTS_D3D12_KHR,
            next: ptr::null_mut(),
            adapterLuid: LUID { LowPart: 0, HighPart: 0 },
            minFeatureLevel: D3D_FEATURE_LEVEL(0),
        };
        let r = unsafe { (fns.get_d3d12_reqs)(instance, system_id, &mut reqs) };
        if !xr_succeeded(r) {
            unsafe {
                (fns.destroy_instance)(instance);
                FreeLibrary(module);
            }
            return Err(format!("xrGetD3D12GraphicsRequirementsKHR failed (XrResult={r})"));
        }

        let binding = XrGraphicsBindingD3D12KHR {
            ty: XR_TYPE_GRAPHICS_BINDING_D3D12_KHR,
            next: ptr::null(),
            device: device.as_raw(),
            queue: queue.as_raw(),
        };
        let sci = XrSessionCreateInfo {
            ty: XR_TYPE_SESSION_CREATE_INFO,
            next: ptr::from_ref(&binding).cast(),
            createFlags: 0,
            systemId: system_id,
        };
        let mut session: XrSession = XR_NULL_HANDLE;
        let r = unsafe { (fns.create_session)(instance, &sci, &mut session) };
        if !xr_succeeded(r) || session == XR_NULL_HANDLE {
            unsafe {
                (fns.destroy_instance)(instance);
                FreeLibrary(module);
            }
            return Err(format!("xrCreateSession(D3D12) failed (XrResult={r})"));
        }

        let rsci = XrReferenceSpaceCreateInfo {
            ty: XR_TYPE_REFERENCE_SPACE_CREATE_INFO,
            next: ptr::null(),
            referenceSpaceType: XR_REFERENCE_SPACE_TYPE_LOCAL,
            poseInReferenceSpace: XrPosef::IDENTITY,
        };
        let mut space: XrSpace = XR_NULL_HANDLE;
        let r = unsafe { (fns.create_reference_space)(session, &rsci, &mut space) };
        if !xr_succeeded(r) || space == XR_NULL_HANDLE {
            unsafe {
                (fns.destroy_session)(session);
                (fns.destroy_instance)(instance);
                FreeLibrary(module);
            }
            return Err(format!("xrCreateReferenceSpace(LOCAL) failed (XrResult={r})"));
        }
        // Create head-locked VIEW reference space (`XR_REFERENCE_SPACE_TYPE_VIEW = 1`) for eye gaze.
        let mut view_space: XrSpace = XR_NULL_HANDLE;
        if eye_gaze_ext {
            let vsci = XrReferenceSpaceCreateInfo {
                ty: XR_TYPE_REFERENCE_SPACE_CREATE_INFO,
                next: ptr::null(),
                referenceSpaceType: 1, // XR_REFERENCE_SPACE_TYPE_VIEW
                poseInReferenceSpace: XrPosef::IDENTITY,
            };
            let vr = unsafe { (fns.create_reference_space)(session, &vsci, &mut view_space) };
            if !xr_succeeded(vr) {
                view_space = XR_NULL_HANDLE;
            }
        }

        // Query recommended stereo eye dimensions.
        let mut view_count = 0u32;
        let r = unsafe {
            (fns.enum_view_configs)(
                instance,
                system_id,
                XR_VIEW_CONFIGURATION_TYPE_PRIMARY_STEREO,
                0,
                &mut view_count,
                ptr::null_mut(),
            )
        };
        if !xr_succeeded(r) || view_count < 2 {
            unsafe {
                (fns.destroy_space)(space);
                (fns.destroy_session)(session);
                (fns.destroy_instance)(instance);
                FreeLibrary(module);
            }
            return Err(format!("xrEnumerateViewConfigurationViews failed (XrResult={r}, count={view_count})"));
        }
        let mut views = vec![
            XrViewConfigurationView {
                ty: XR_TYPE_VIEW_CONFIGURATION_VIEW,
                next: ptr::null_mut(),
                recommendedImageRectWidth: 0,
                maxImageRectWidth: 0,
                recommendedImageRectHeight: 0,
                maxImageRectHeight: 0,
                recommendedSwapchainSampleCount: 1,
                maxSwapchainSampleCount: 1,
            };
            view_count as usize
        ];
        let r = unsafe {
            (fns.enum_view_configs)(
                instance,
                system_id,
                XR_VIEW_CONFIGURATION_TYPE_PRIMARY_STEREO,
                view_count,
                &mut view_count,
                views.as_mut_ptr(),
            )
        };
        if !xr_succeeded(r) {
            unsafe {
                (fns.destroy_space)(space);
                (fns.destroy_session)(session);
                (fns.destroy_instance)(instance);
                FreeLibrary(module);
            }
            return Err(format!("xrEnumerateViewConfigurationViews fill failed (XrResult={r})"));
        }

        // Prefer R8G8B8A8_UNORM_SRGB so the OpenXR compositor treats our sRGB-encoded
        // game pixels as sRGB (no double-gamma / washed-out blacks!). Our compute shader
        // writes into an R8G8B8A8_UNORM staging UAV and CopyResource copies the exact
        // sRGB bytes into the sRGB swapchain image.
        let mut fmt_count = 0u32;
        let _ = unsafe { (fns.enum_swapchain_formats)(session, 0, &mut fmt_count, ptr::null_mut()) };
        let mut fmts = vec![0i64; fmt_count as usize];
        if fmt_count > 0 {
            let _ = unsafe { (fns.enum_swapchain_formats)(session, fmt_count, &mut fmt_count, fmts.as_mut_ptr()) };
        }
        let preferred = [
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R10G10B10A2_UNORM,
        ];
        let chosen_format = preferred
            .into_iter()
            .find(|f| fmts.contains(&(f.0 as i64)))
            .unwrap_or_else(|| {
                fmts.first().map(|&f| DXGI_FORMAT(f as i32)).unwrap_or(DXGI_FORMAT_R8G8B8A8_UNORM)
            });

        let scale = eye_scale.clamp(0.5, 1.5);
        let auto_max_eye = if (512..=4096).contains(&src_max_dim) {
            src_max_dim
        } else {
            3600
        };
        let max_eye: u32 = std::env::var("LARP_VR_MAX_EYE")
            .ok()
            .and_then(|v| {
                let t = v.trim();
                if t.eq_ignore_ascii_case("auto") {
                    None
                } else {
                    t.parse::<u32>().ok()
                }
            })
            .filter(|&v| (512..=4096).contains(&v))
            .unwrap_or(auto_max_eye);
        let make_eye = |v: &XrViewConfigurationView| -> Result<EyeSwapchain, String> {
            let mut w = (v.recommendedImageRectWidth as f32 * scale).round() as u32;
            let mut h = (v.recommendedImageRectHeight as f32 * scale).round() as u32;
            let largest = w.max(h);
            if largest > max_eye {
                let s = max_eye as f32 / largest as f32;
                w = (w as f32 * s).round() as u32;
                h = (h as f32 * s).round() as u32;
            }
            w = w.clamp(256, v.maxImageRectWidth.max(256)) & !7;
            h = h.clamp(256, v.maxImageRectHeight.max(256)) & !7;

            // Request COLOR_ATTACHMENT + TRANSFER_DST + SAMPLED; our stereo compute pass
            // writes to our own UAV staging textures and CopyResource's into the OpenXR
            // swapchain images so we never hit runtime swapchain UAV flag mismatches.
            let try_create = |usage: XrFlags64, fmt: DXGI_FORMAT| -> Result<XrSwapchain, XrResult> {
                let info = XrSwapchainCreateInfo {
                    ty: XR_TYPE_SWAPCHAIN_CREATE_INFO,
                    next: ptr::null(),
                    createFlags: 0,
                    usageFlags: usage,
                    format: fmt.0 as i64,
                    sampleCount: 1,
                    width: w,
                    height: h,
                    faceCount: 1,
                    arraySize: 1,
                    mipCount: 1,
                };
                let mut sc: XrSwapchain = XR_NULL_HANDLE;
                let r = unsafe { (fns.create_swapchain)(session, &info, &mut sc) };
                if xr_succeeded(r) && sc != XR_NULL_HANDLE { Ok(sc) } else { Err(r) }
            };

            let sc = try_create(
                XR_SWAPCHAIN_USAGE_COLOR_ATTACHMENT_BIT
                    | XR_SWAPCHAIN_USAGE_SAMPLED_BIT
                    | XR_SWAPCHAIN_USAGE_TRANSFER_DST_BIT,
                chosen_format,
            )
            .map_err(|r| format!("xrCreateSwapchain({w}x{h}, fmt={}) failed: {r}", chosen_format.0))?;
            let (handle, uav_capable) = (sc, false);

            let mut img_count = 0u32;
            let r = unsafe { (fns.enum_swapchain_images)(handle, 0, &mut img_count, ptr::null_mut()) };
            if !xr_succeeded(r) || img_count == 0 {
                unsafe { (fns.destroy_swapchain)(handle) };
                return Err(format!("xrEnumerateSwapchainImages failed: {r}"));
            }
            let mut raw_imgs = vec![
                XrSwapchainImageD3D12KHR {
                    ty: XR_TYPE_SWAPCHAIN_IMAGE_D3D12_KHR,
                    next: ptr::null_mut(),
                    texture: ptr::null_mut(),
                };
                img_count as usize
            ];
            let r = unsafe { (fns.enum_swapchain_images)(handle, img_count, &mut img_count, raw_imgs.as_mut_ptr()) };
            if !xr_succeeded(r) {
                unsafe { (fns.destroy_swapchain)(handle) };
                return Err(format!("xrEnumerateSwapchainImages fill failed: {r}"));
            }
            let mut images = Vec::with_capacity(img_count as usize);
            for img in &raw_imgs {
                if img.texture.is_null() {
                    unsafe { (fns.destroy_swapchain)(handle) };
                    return Err("OpenXR returned null ID3D12Resource swapchain image".into());
                }
                // SAFETY: OpenXR owns the COM object; borrow and AddRef via `from_raw_borrowed` + clone.
                let res: ID3D12Resource = unsafe {
                    ID3D12Resource::from_raw_borrowed(&img.texture)
                        .ok_or_else(|| "invalid ID3D12Resource pointer from OpenXR".to_string())?
                        .clone()
                };
                images.push(res);
            }
            Ok(EyeSwapchain { handle, width: w, height: h, format: chosen_format, uav_capable, images })
        };

        let left = match make_eye(&views[0]) {
            Ok(e) => e,
            Err(e) => {
                unsafe {
                    (fns.destroy_space)(space);
                    (fns.destroy_session)(session);
                    (fns.destroy_instance)(instance);
                    FreeLibrary(module);
                }
                return Err(e);
            }
        };
        let right = match make_eye(&views[1]) {
            Ok(e) => e,
            Err(e) => {
                unsafe {
                    (fns.destroy_swapchain)(left.handle);
                    (fns.destroy_space)(space);
                    (fns.destroy_session)(session);
                    (fns.destroy_instance)(instance);
                    FreeLibrary(module);
                }
                return Err(e);
            }
        };

        let actions = match init_controller_actions(&fns, instance, session, eye_gaze_ext) {
            Ok(a) => {
                super::vr_log("vr: OpenXR controller actions attached (Touch / Index / WMR / Vive)");
                Some(a)
            }
            Err(e) => {
                super::vr_log(&format!("vr: OpenXR controller actions skipped: {e}"));
                None
            }
        };

        tracing::info!(
            eye_w = left.width,
            eye_h = left.height,
            format = chosen_format.0,
            uav = left.uav_capable,
            images = left.images.len(),
            controllers = actions.is_some(),
            eye_tracking = eye_gaze_ext,
            "vr: OpenXR D3D12 session initialized"
        );

        Ok(Self {
            module,
            instance,
            system_id,
            session,
            space,
            view_space,
            fns,
            actions,
            eyes: [left, right],
            quad: None,
            quad_visible: false,
            quad_aspect: 16.0 / 9.0,
            session_state: XR_SESSION_STATE_UNKNOWN,
            session_running: false,
            exit_requested: false,
            local_changes: LocalChanges::default(),
            last_valid_views: None,
        })
    }

    /// Polls OpenXR events and drives the session state machine (`READY` -> `xrBeginSession`, etc.).
    pub fn poll_events(&mut self) {
        loop {
            let mut ev = XrEventDataBuffer {
                ty: XR_TYPE_EVENT_DATA_BUFFER,
                next: ptr::null(),
                varying: [0; 4000],
            };
            let r = unsafe { (self.fns.poll_event)(self.instance, &mut ev) };
            if r != XR_SUCCESS {
                break;
            }
            match ev.ty {
                XR_TYPE_EVENT_DATA_SESSION_STATE_CHANGED => {
                    let changed = unsafe { &*ptr::from_ref(&ev).cast::<XrEventDataSessionStateChanged>() };
                    if super::level_recenter() && changed.session != self.session {
                        continue;
                    }
                    self.session_state = changed.state;
                    super::vr_log(&format!("vr: OpenXR session state -> {}", changed.state));
                    tracing::info!(state = changed.state, "vr: OpenXR session state changed");
                    match changed.state {
                        XR_SESSION_STATE_READY if !self.session_running => {
                            let bi = XrSessionBeginInfo {
                                ty: XR_TYPE_SESSION_BEGIN_INFO,
                                next: ptr::null(),
                                primaryViewConfigurationType: XR_VIEW_CONFIGURATION_TYPE_PRIMARY_STEREO,
                            };
                            let br = unsafe { (self.fns.begin_session)(self.session, &bi) };
                            if xr_succeeded(br) {
                                self.session_running = true;
                                super::vr_log("vr: xrBeginSession succeeded; session running!");
                                tracing::info!("vr: OpenXR session running");
                            } else {
                                super::vr_log(&format!("vr: xrBeginSession FAILED: {br}"));
                                tracing::warn!(result = br, "vr: xrBeginSession failed");
                            }
                        }
                        XR_SESSION_STATE_STOPPING => {
                            if super::level_recenter() {
                                self.local_changes = LocalChanges::default();
                                self.last_valid_views = None;
                            }
                            if self.session_running {
                                let _ = unsafe { (self.fns.end_session)(self.session) };
                                self.session_running = false;
                            }
                        }
                        XR_SESSION_STATE_EXITING | XR_SESSION_STATE_LOSS_PENDING => {
                            self.exit_requested = true;
                        }
                        _ => {}
                    }
                }
                // Keep the previous numeric trigger in legacy mode. Only the
                // correctly typed event (40) may be read as a change payload.
                25 if !super::level_recenter() => super::recenter(),
                XR_TYPE_EVENT_DATA_REFERENCE_SPACE_CHANGE_PENDING if super::level_recenter() => {
                    let change = unsafe { &*ptr::from_ref(&ev).cast::<XrEventDataReferenceSpaceChangePending>() };
                    if self.local_changes.schedule(
                        self.session_running && change.session == self.session,
                        change.referenceSpaceType,
                        change.changeTime,
                    ) {
                        super::vr_log(&format!("vr: LOCAL space change pending at {}", change.changeTime));
                    }
                }
                XR_TYPE_EVENT_DATA_INSTANCE_LOSS_PENDING => {
                    self.exit_requested = true;
                }
                _ => {}
            }
        }
    }

    /// Waits for the next OpenXR frame, begins it, locates stereo views, and acquires both eye swapchain images.
    pub(super) fn begin_frame(&mut self, waiter: Option<&mut FrameWaiter>, prepare: impl FnMut() -> bool)
        -> Result<Option<AcquiredFrame>, String> {
        static LOGGED_WAIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        static LOGGED_RENDER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        static LOGGED_FALSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        self.poll_events();
        if self.exit_requested || !self.session_running {
            return Ok(None);
        }
        let first_wait = !LOGGED_WAIT.swap(true, std::sync::atomic::Ordering::Relaxed);
        if first_wait {
            super::vr_log("vr: calling xrWaitFrame...");
        }
        let (r, time, period, render) = match waiter {
            Some(worker) => worker.overlap(self.fns.wait_frame, self.session, prepare)?,
            None => wait_once(self.fns.wait_frame, self.session),
        };
        let frame_state = XrFrameState {
            ty: XR_TYPE_FRAME_STATE, next: ptr::null_mut(), predictedDisplayTime: time,
            predictedDisplayPeriod: period, shouldRender: render,
        };
        if !xr_succeeded(r) {
            return Err(format!("xrWaitFrame failed: {r}"));
        }
        if first_wait {
            super::vr_log(&format!(
                "vr: xrWaitFrame returned ok (shouldRender={}, time={}, period={})",
                frame_state.shouldRender, frame_state.predictedDisplayTime, frame_state.predictedDisplayPeriod
            ));
        }

        let begin_info = XrFrameBeginInfo { ty: XR_TYPE_FRAME_BEGIN_INFO, next: ptr::null() };
        let r = unsafe { (self.fns.begin_frame)(self.session, &begin_info) };
        if !xr_succeeded(r) {
            return Err(format!("xrBeginFrame failed: {r}"));
        }

        if frame_state.shouldRender == XR_FALSE {
            if !LOGGED_FALSE.swap(true, std::sync::atomic::Ordering::Relaxed) {
                super::vr_log("vr: shouldRender=0; submitting 0-layer xrEndFrame");
            }
            // Must still call xrEndFrame with 0 layers.
            let end_info = XrFrameEndInfo {
                ty: XR_TYPE_FRAME_END_INFO,
                next: ptr::null(),
                displayTime: frame_state.predictedDisplayTime,
                environmentBlendMode: XR_ENVIRONMENT_BLEND_MODE_OPAQUE,
                layerCount: 0,
                layers: ptr::null(),
            };
            let er = unsafe { (self.fns.end_frame)(self.session, &end_info) };
            if !xr_succeeded(er) {
                super::vr_log(&format!("vr: 0-layer xrEndFrame failed: {er}"));
            }
            return Ok(None);
        }
        if !LOGGED_RENDER.swap(true, std::sync::atomic::Ordering::Relaxed) {
            super::vr_log("vr: shouldRender=1; locating views and acquiring swapchain images");
        }

        let locate_info = XrViewLocateInfo {
            ty: XR_TYPE_VIEW_LOCATE_INFO,
            next: ptr::null(),
            viewConfigurationType: XR_VIEW_CONFIGURATION_TYPE_PRIMARY_STEREO,
            displayTime: frame_state.predictedDisplayTime,
            space: self.space,
        };
        let mut view_state = XrViewState { ty: XR_TYPE_VIEW_STATE, next: ptr::null_mut(), viewStateFlags: 0 };
        let mut views = [XrView::default(); 2];
        let mut view_count = 0u32;
        let r = unsafe {
            (self.fns.locate_views)(
                self.session,
                &locate_info,
                &mut view_state,
                2,
                &mut view_count,
                views.as_mut_ptr(),
            )
        };
        let locate_ok = xr_succeeded(r) && view_count >= 2;
        let raw_orient_valid = locate_ok && (view_state.viewStateFlags & XR_VIEW_STATE_ORIENTATION_VALID_BIT) != 0;
        let raw_pos_valid = locate_ok && (view_state.viewStateFlags & XR_VIEW_STATE_POSITION_VALID_BIT) != 0;
        let space_changed = self.local_changes.prepare_views(frame_state.predictedDisplayTime, &mut self.last_valid_views);
        let Some((views, orientation_valid, position_valid)) = resolve_dropout_views(
            &mut self.last_valid_views,
            locate_ok,
            views,
            raw_orient_valid,
            raw_pos_valid,
            std::time::Instant::now(),
        ) else {
            let end_info = XrFrameEndInfo {
                ty: XR_TYPE_FRAME_END_INFO,
                next: ptr::null(),
                displayTime: frame_state.predictedDisplayTime,
                environmentBlendMode: XR_ENVIRONMENT_BLEND_MODE_OPAQUE,
                layerCount: 0,
                layers: ptr::null(),
            };
            let _ = unsafe { (self.fns.end_frame)(self.session, &end_info) };
            return Err(format!("xrLocateViews failed: {r}"));
        };

        let mut indices = [0u32; 2];
        for e in 0..2 {
            let acq = XrSwapchainImageAcquireInfo { ty: XR_TYPE_SWAPCHAIN_IMAGE_ACQUIRE_INFO, next: ptr::null() };
            let r = unsafe { (self.fns.acquire_swapchain_image)(self.eyes[e].handle, &acq, &mut indices[e]) };
            if !xr_succeeded(r) {
                return Err(format!("xrAcquireSwapchainImage(eye={e}) failed: {r}"));
            }
            let wait = XrSwapchainImageWaitInfo {
                ty: XR_TYPE_SWAPCHAIN_IMAGE_WAIT_INFO,
                next: ptr::null(),
                timeout: XR_INFINITE_DURATION,
            };
            let r = unsafe { (self.fns.wait_swapchain_image)(self.eyes[e].handle, &wait) };
            if !xr_succeeded(r) {
                return Err(format!("xrWaitSwapchainImage(eye={e}) failed: {r}"));
            }
        }

        // Keep the notification pending if locating views or acquiring an eye failed.
        if space_changed {
            self.local_changes.acknowledge(frame_state.predictedDisplayTime);
        }
        Ok(Some(AcquiredFrame {
            predicted_display_time: frame_state.predictedDisplayTime,
            predicted_display_period: frame_state.predictedDisplayPeriod,
            should_render: true,
            views,
            orientation_valid,
            position_valid,
            raw_orientation_valid: raw_orient_valid,
            raw_position_valid: raw_pos_valid,
            space_changed,
            image_indices: indices,
        }))
    }

    /// Ensures a lazily-allocated quad swapchain matches `w x h`, acquires &
    /// waits for the next writable image, and returns `(resource, format)`.
    pub fn acquire_quad_image(&mut self, w: u32, h: u32) -> Result<(ID3D12Resource, DXGI_FORMAT), String> {
        let needs_create = match self.quad.as_ref() {
            Some(q) => q.width != w || q.height != h,
            None => true,
        };
        if needs_create {
            if let Some(mut old) = self.quad.take() {
                old.images.clear();
                if old.handle != XR_NULL_HANDLE {
                    unsafe {
                        let _ = (self.fns.destroy_swapchain)(old.handle);
                    }
                }
            }
            let mut fmt_count = 0u32;
            let _ = unsafe { (self.fns.enum_swapchain_formats)(self.session, 0, &mut fmt_count, ptr::null_mut()) };
            let mut fmts = vec![0i64; fmt_count as usize];
            if fmt_count > 0 {
                let _ = unsafe {
                    (self.fns.enum_swapchain_formats)(self.session, fmt_count, &mut fmt_count, fmts.as_mut_ptr())
                };
            }
            // Prefer BGRA sRGB/UNORM (direct Direct2D match), fall back to RGBA sRGB/UNORM.
            let candidates = [
                DXGI_FORMAT(91), // B8G8R8A8_UNORM_SRGB
                DXGI_FORMAT(87), // B8G8R8A8_UNORM
                DXGI_FORMAT(29), // R8G8B8A8_UNORM_SRGB
                DXGI_FORMAT(28), // R8G8B8A8_UNORM
            ];
            let chosen = candidates
                .iter()
                .copied()
                .find(|c| fmts.contains(&(c.0 as i64)))
                .unwrap_or(self.eyes[0].format);
            let usage_candidates = [
                XR_SWAPCHAIN_USAGE_SAMPLED_BIT | XR_SWAPCHAIN_USAGE_TRANSFER_DST_BIT,
                XR_SWAPCHAIN_USAGE_COLOR_ATTACHMENT_BIT
                    | XR_SWAPCHAIN_USAGE_SAMPLED_BIT
                    | XR_SWAPCHAIN_USAGE_TRANSFER_DST_BIT,
            ];
            let mut handle: XrSwapchain = XR_NULL_HANDLE;
            let mut fmt = chosen;
            let mut last_err = 0i32;
            'outer: for &cand in &candidates {
                if !fmts.is_empty() && !fmts.contains(&(cand.0 as i64)) && cand != self.eyes[0].format {
                    continue;
                }
                for &usage in &usage_candidates {
                    let info = XrSwapchainCreateInfo {
                        ty: XR_TYPE_SWAPCHAIN_CREATE_INFO,
                        next: ptr::null(),
                        createFlags: 0,
                        usageFlags: usage,
                        format: cand.0 as i64,
                        sampleCount: 1,
                        width: w,
                        height: h,
                        faceCount: 1,
                        arraySize: 1,
                        mipCount: 1,
                    };
                    let mut sc: XrSwapchain = XR_NULL_HANDLE;
                    let r = unsafe { (self.fns.create_swapchain)(self.session, &info, &mut sc) };
                    if xr_succeeded(r) && sc != XR_NULL_HANDLE {
                        handle = sc;
                        fmt = cand;
                        break 'outer;
                    }
                    last_err = r;
                }
            }
            if handle == XR_NULL_HANDLE {
                return Err(format!("xrCreateSwapchain(quad {w}x{h}, avail={fmts:?}) failed: {last_err}"));
            }
            let mut img_count = 0u32;
            let r = unsafe { (self.fns.enum_swapchain_images)(handle, 0, &mut img_count, ptr::null_mut()) };
            if !xr_succeeded(r) || img_count == 0 {
                unsafe { (self.fns.destroy_swapchain)(handle) };
                return Err(format!("xrEnumerateSwapchainImages(quad) failed: {r}"));
            }
            let mut raw_imgs = vec![
                XrSwapchainImageD3D12KHR {
                    ty: XR_TYPE_SWAPCHAIN_IMAGE_D3D12_KHR,
                    next: ptr::null_mut(),
                    texture: ptr::null_mut(),
                };
                img_count as usize
            ];
            let r = unsafe {
                (self.fns.enum_swapchain_images)(
                    handle,
                    img_count,
                    &mut img_count,
                    raw_imgs.as_mut_ptr().cast(),
                )
            };
            if !xr_succeeded(r) {
                unsafe { (self.fns.destroy_swapchain)(handle) };
                return Err(format!("xrEnumerateSwapchainImages(quad fill) failed: {r}"));
            }
            let mut images = Vec::with_capacity(img_count as usize);
            for img in &raw_imgs {
                if img.texture.is_null() {
                    unsafe { (self.fns.destroy_swapchain)(handle) };
                    return Err("OpenXR returned null quad swapchain image".into());
                }
                let res: ID3D12Resource = unsafe {
                    ID3D12Resource::from_raw_borrowed(&img.texture)
                        .ok_or_else(|| "invalid quad ID3D12Resource pointer".to_string())?
                        .clone()
                };
                images.push(res);
            }
            super::vr_log(&format!("vr: OpenXR Kerosene quad swapchain created: {w}x{h}, fmt={}, images={}", fmt.0, images.len()));
            self.quad = Some(EyeSwapchain {
                handle,
                width: w,
                height: h,
                format: fmt,
                uav_capable: false,
                images,
            });
        }
        let q = self.quad.as_ref().ok_or("quad swapchain missing")?;
        let mut idx = 0u32;
        let acq = XrSwapchainImageAcquireInfo { ty: XR_TYPE_SWAPCHAIN_IMAGE_ACQUIRE_INFO, next: ptr::null() };
        let r = unsafe { (self.fns.acquire_swapchain_image)(q.handle, &acq, &mut idx) };
        if !xr_succeeded(r) {
            return Err(format!("xrAcquireSwapchainImage(quad) failed: {r}"));
        }
        let wait = XrSwapchainImageWaitInfo {
            ty: XR_TYPE_SWAPCHAIN_IMAGE_WAIT_INFO,
            next: ptr::null(),
            timeout: 100_000_000,
        };
        let r = unsafe { (self.fns.wait_swapchain_image)(q.handle, &wait) };
        if !xr_succeeded(r) {
            let rel = XrSwapchainImageReleaseInfo { ty: XR_TYPE_SWAPCHAIN_IMAGE_RELEASE_INFO, next: ptr::null() };
            let _ = unsafe { (self.fns.release_swapchain_image)(q.handle, &rel) };
            return Err(format!("xrWaitSwapchainImage(quad) failed: {r}"));
        }
        let res = q
            .images
            .get(idx as usize)
            .cloned()
            .ok_or_else(|| format!("quad image index {idx} out of range"))?;
        Ok((res, q.format))
    }

    pub fn release_quad_image(&mut self) {
        if let Some(ref q) = self.quad {
            let rel = XrSwapchainImageReleaseInfo { ty: XR_TYPE_SWAPCHAIN_IMAGE_RELEASE_INFO, next: ptr::null() };
            let _ = unsafe { (self.fns.release_swapchain_image)(q.handle, &rel) };
        }
    }

    pub fn set_quad_visible(&mut self, visible: bool, aspect: f32) {
        self.quad_visible = visible;
        if aspect.is_finite() && aspect > 0.2 && aspect < 5.0 {
            self.quad_aspect = aspect;
        }
    }

    /// Releases both eye swapchain images and submits the single opaque projection layer to OpenXR.
    /// `render_poses` are the head poses the stereo pair was warped from so OpenXR's
    /// native reprojection corrects only the residual rotation since rendering.
    pub fn end_frame(&mut self, frame: &AcquiredFrame, render_poses: [XrPosef; 2], submit_fovs: [XrFovf; 2]) -> Result<(), String> {
        for e in 0..2 {
            let rel = XrSwapchainImageReleaseInfo { ty: XR_TYPE_SWAPCHAIN_IMAGE_RELEASE_INFO, next: ptr::null() };
            let r = unsafe { (self.fns.release_swapchain_image)(self.eyes[e].handle, &rel) };
            if !xr_succeeded(r) {
                return Err(format!("xrReleaseSwapchainImage(eye={e}) failed: {r}"));
            }
        }

        let proj_views = [0usize, 1].map(|e| XrCompositionLayerProjectionView {
            ty: XR_TYPE_COMPOSITION_LAYER_PROJECTION_VIEW,
            next: ptr::null(),
            pose: render_poses[e],
            fov: submit_fovs[e],
            subImage: XrSwapchainSubImage {
                swapchain: self.eyes[e].handle,
                imageRect: XrRect2Di {
                    offset: XrOffset2Di { x: 0, y: 0 },
                    extent: XrExtent2Di { width: self.eyes[e].width as i32, height: self.eyes[e].height as i32 },
                },
                imageArrayIndex: 0,
            },
        });

        let proj_layer = XrCompositionLayerProjection {
            ty: XR_TYPE_COMPOSITION_LAYER_PROJECTION,
            next: ptr::null(),
            layerFlags: 0,
            space: self.space,
            viewCount: 2,
            views: proj_views.as_ptr(),
        };
        let proj_ptr = ptr::from_ref(&proj_layer).cast::<XrCompositionLayerBaseHeader>();
        let quad_layer = self.quad.as_ref().map(|q| {
            let w = 1.45f32;
            let h = (w / self.quad_aspect.max(0.5)).clamp(0.4, 1.45);
            XrCompositionLayerQuad {
                ty: XR_TYPE_COMPOSITION_LAYER_QUAD,
                next: ptr::null(),
                layerFlags: XR_COMPOSITION_LAYER_BLEND_TEXTURE_SOURCE_ALPHA_BIT,
                space: self.view_space,
                eyeVisibility: XR_EYE_VISIBILITY_BOTH,
                subImage: XrSwapchainSubImage {
                    swapchain: q.handle,
                    imageRect: XrRect2Di {
                        offset: XrOffset2Di { x: 0, y: 0 },
                        extent: XrExtent2Di { width: q.width as i32, height: q.height as i32 },
                    },
                    imageArrayIndex: 0,
                },
                pose: XrPosef {
                    orientation: XrQuaternionf::IDENTITY,
                    position: XrVector3f { x: 0.0, y: 0.0, z: -1.35 },
                },
                size: XrExtent2Df { width: w, height: h },
            }
        });
        let mut layer_ptrs: [*const XrCompositionLayerBaseHeader; 2] = [proj_ptr, ptr::null()];
        let mut layer_count = 1u32;
        if self.quad_visible
            && self.view_space != XR_NULL_HANDLE
            && let Some(ref ql) = quad_layer
        {
            layer_ptrs[1] = ptr::from_ref(ql).cast::<XrCompositionLayerBaseHeader>();
            layer_count = 2;
        }
        let end_info = XrFrameEndInfo {
            ty: XR_TYPE_FRAME_END_INFO,
            next: ptr::null(),
            displayTime: frame.predicted_display_time,
            environmentBlendMode: XR_ENVIRONMENT_BLEND_MODE_OPAQUE,
            layerCount: layer_count,
            layers: layer_ptrs.as_ptr(),
        };
        let r = unsafe { (self.fns.end_frame)(self.session, &end_info) };
        if !xr_succeeded(r) {
            return Err(format!("xrEndFrame failed: {r}"));
        }
        Ok(())
    }

    /// Syncs the OpenXR action set and returns the latest VR controller sticks, triggers, grips, buttons, and hand poses.
    pub fn poll_controllers(&self, display_time: XrTime) -> VrControllerState {
        let Some(ref a) = self.actions else {
            return VrControllerState::default();
        };
        if !self.session_running || self.session_state != XR_SESSION_STATE_FOCUSED {
            return VrControllerState::default();
        }
        let active_set = XrActiveActionSet { actionSet: a.set, subactionPath: XR_NULL_PATH };
        let sync = XrActionsSyncInfo {
            ty: XR_TYPE_ACTIONS_SYNC_INFO,
            next: ptr::null(),
            countActiveActionSets: 1,
            activeActionSets: &active_set,
        };
        let r = unsafe { (self.fns.sync_actions)(self.session, &sync) };
        if !xr_succeeded(r) {
            return VrControllerState::default();
        }

        let any_active = std::cell::Cell::new(false);
        let get_v2 = |action: XrAction| -> (f32, f32) {
            let gi = XrActionStateGetInfo { ty: XR_TYPE_ACTION_STATE_GET_INFO, next: ptr::null(), action, subactionPath: XR_NULL_PATH };
            let mut st = XrActionStateVector2f {
                ty: XR_TYPE_ACTION_STATE_VECTOR2F,
                next: ptr::null_mut(),
                currentState: XrVector2f::default(),
                changedSinceLastSync: XR_FALSE,
                lastChangeTime: 0,
                isActive: XR_FALSE,
            };
            if xr_succeeded(unsafe { (self.fns.get_vec2)(self.session, &gi, &mut st) }) && st.isActive != XR_FALSE {
                any_active.set(true);
                (st.currentState.x.clamp(-1.0, 1.0), st.currentState.y.clamp(-1.0, 1.0))
            } else {
                (0.0, 0.0)
            }
        };
        let get_f = |action: XrAction| -> f32 {
            let gi = XrActionStateGetInfo { ty: XR_TYPE_ACTION_STATE_GET_INFO, next: ptr::null(), action, subactionPath: XR_NULL_PATH };
            let mut st = XrActionStateFloat {
                ty: XR_TYPE_ACTION_STATE_FLOAT,
                next: ptr::null_mut(),
                currentState: 0.0,
                changedSinceLastSync: XR_FALSE,
                lastChangeTime: 0,
                isActive: XR_FALSE,
            };
            if xr_succeeded(unsafe { (self.fns.get_float)(self.session, &gi, &mut st) }) && st.isActive != XR_FALSE {
                any_active.set(true);
                st.currentState.clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        let get_b = |action: XrAction| -> bool {
            let gi = XrActionStateGetInfo { ty: XR_TYPE_ACTION_STATE_GET_INFO, next: ptr::null(), action, subactionPath: XR_NULL_PATH };
            let mut st = XrActionStateBoolean {
                ty: XR_TYPE_ACTION_STATE_BOOLEAN,
                next: ptr::null_mut(),
                currentState: XR_FALSE,
                changedSinceLastSync: XR_FALSE,
                lastChangeTime: 0,
                isActive: XR_FALSE,
            };
            if xr_succeeded(unsafe { (self.fns.get_bool)(self.session, &gi, &mut st) }) && st.isActive != XR_FALSE {
                any_active.set(true);
                st.currentState != XR_FALSE
            } else {
                false
            }
        };
        let locate = |space: XrSpace| -> (XrPosef, bool, bool) {
            if space == XR_NULL_HANDLE || display_time == 0 {
                return (XrPosef::IDENTITY, false, false);
            }
            let mut loc = XrSpaceLocation {
                ty: XR_TYPE_SPACE_LOCATION,
                next: ptr::null_mut(),
                locationFlags: 0,
                pose: XrPosef::IDENTITY,
            };
            if xr_succeeded(unsafe { (self.fns.locate_space)(space, self.space, display_time, &mut loc) }) {
                let pos_ok = (loc.locationFlags & XR_SPACE_LOCATION_POSITION_VALID_BIT) != 0;
                let ori_ok = (loc.locationFlags & XR_SPACE_LOCATION_ORIENTATION_VALID_BIT) != 0;
                if pos_ok || ori_ok {
                    any_active.set(true);
                }
                (loc.pose, pos_ok, ori_ok)
            } else {
                (XrPosef::IDENTITY, false, false)
            }
        };

        let (left_x, left_y) = get_v2(a.left_stick);
        let (right_x, right_y) = get_v2(a.right_stick);
        let left_trigger = get_f(a.left_trigger);
        let right_trigger = get_f(a.right_trigger);
        let left_grip = get_f(a.left_grip) > 0.5;
        let right_grip = get_f(a.right_grip) > 0.5;
        let a_btn = get_b(a.btn_a);
        let b_btn = get_b(a.btn_b);
        let a_touch = get_b(a.btn_a_touch);
        let b_touch = get_b(a.btn_b_touch);
        let x_btn = get_b(a.btn_x);
        let y_btn = get_b(a.btn_y);
        let left_stick_click = get_b(a.left_stick_click);
        let right_stick_click = get_b(a.right_stick_click);
        let right_thumbrest = get_b(a.right_thumbrest);
        let menu = get_b(a.btn_menu);
        let (left_pose, left_pos_valid, left_ori_valid) = locate(a.left_space);
        let (right_pose, right_pos_valid, right_aim_valid) = locate(a.right_space);
        let mut grips = [None; 2];
        if super::tracked_hands()!=0 {
            let (right, pos, ori)=locate(a.glove_space);
            let (left_pointer, _, left_valid) = locate(a.left_pointer_space);
            // Grip anchors the palm. The runtime's pointing frame supplies wrist
            // orientation, independently of the tracking origin of that frame.
            grips = [
                hand_pose(left_pose, left_pos_valid, left_ori_valid, left_pointer, left_valid),
                hand_pose(right, pos, ori, right_pose, right_aim_valid),
            ];
        }
        let (eye_gaze_tan, eye_gaze_valid) = if a.eye_gaze_space != XR_NULL_HANDLE
            && self.view_space != XR_NULL_HANDLE
            && display_time != 0
        {
            let mut loc = XrSpaceLocation {
                ty: XR_TYPE_SPACE_LOCATION,
                next: ptr::null_mut(),
                locationFlags: 0,
                pose: XrPosef::IDENTITY,
            };
            if xr_succeeded(unsafe {
                (self.fns.locate_space)(a.eye_gaze_space, self.view_space, display_time, &mut loc)
            }) && (loc.locationFlags & XR_SPACE_LOCATION_ORIENTATION_VALID_BIT) != 0
            {
                // Rotate head-forward `(0, 0, -1)` by `loc.pose.orientation` in VIEW space.
                let q = loc.pose.orientation;
                let gx = -2.0 * (q.x * q.z + q.w * q.y);
                let gy = -2.0 * (q.y * q.z - q.w * q.x);
                let gz = -(1.0 - 2.0 * (q.x * q.x + q.y * q.y));
                if gz < -0.15 && gx.is_finite() && gy.is_finite() {
                    ([(gx / -gz).clamp(-1.5, 1.5), (gy / -gz).clamp(-1.5, 1.5)], true)
                } else {
                    ([0.0, 0.0], false)
                }
            } else {
                ([0.0, 0.0], false)
            }
        } else {
            ([0.0, 0.0], false)
        };

        VrControllerState {
            active: any_active.get(),
            left_x,
            left_y,
            right_x,
            right_y,
            left_trigger,
            right_trigger,
            left_grip,
            right_grip,
            a: a_btn,
            b: b_btn,
            a_touch,
            b_touch,
            x: x_btn,
            y: y_btn,
            left_stick_click,
            right_stick_click,
            right_thumbrest,
            menu,
            grips,
            left_pos: left_pose.position,
            left_pos_valid,
            right_pos: right_pose.position,
            right_pos_valid,
            right_aim_quat: right_pose.orientation,
            right_aim_valid,
            eye_gaze_tan,
            eye_gaze_valid,
        }
    }

    /// Raw grip and aim poses of both controllers at `display_time`, for the optional pose
    /// export (`pose_export.rs`). Call after [`Self::poll_controllers`] in the same frame, which
    /// has already synced the actions. Each entry is (pose, position valid, orientation valid).
    pub fn locate_hands(&self, display_time: XrTime) -> HandPoses {
        let none = (XrPosef::IDENTITY, false, false);
        let Some(ref a) = self.actions else {
            return HandPoses { left_grip: none, left_aim: none, right_grip: none, right_aim: none };
        };
        let locate = |space: XrSpace| -> (XrPosef, bool, bool) {
            if space == XR_NULL_HANDLE || display_time == 0 || !self.session_running {
                return none;
            }
            let mut loc = XrSpaceLocation {
                ty: XR_TYPE_SPACE_LOCATION,
                next: ptr::null_mut(),
                locationFlags: 0,
                pose: XrPosef::IDENTITY,
            };
            if xr_succeeded(unsafe { (self.fns.locate_space)(space, self.space, display_time, &mut loc) }) {
                (
                    loc.pose,
                    (loc.locationFlags & XR_SPACE_LOCATION_POSITION_VALID_BIT) != 0,
                    (loc.locationFlags & XR_SPACE_LOCATION_ORIENTATION_VALID_BIT) != 0,
                )
            } else {
                none
            }
        };
        HandPoses {
            left_grip: locate(a.left_space),
            left_aim: locate(a.left_pointer_space),
            right_grip: locate(a.glove_space),
            right_aim: locate(a.right_space),
        }
    }

    /// Drives left & right VR controller haptics (`0.0..=1.0`).
    /// Rate-limits OpenXR haptic IPC to ~22 Hz (unless amplitude jumps sharply) so ambient
    /// rumble never stalls the OpenXR render thread, and stops immediately when zero.
    pub fn apply_haptics(&mut self, left: f32, right: f32, now_ms: u64) {
        if !self.session_running || self.session_state != XR_SESSION_STATE_FOCUSED {
            return;
        }
        let Some(ref mut a) = self.actions else { return };
        let hands = [
            (0usize, a.left_haptic, left.clamp(0.0, 1.0)),
            (1usize, a.right_haptic, right.clamp(0.0, 1.0)),
        ];
        for (idx, action, amp) in hands {
            if action == XR_NULL_HANDLE {
                continue;
            }
            let info = XrHapticActionInfo {
                ty: XR_TYPE_HAPTIC_ACTION_INFO,
                next: ptr::null(),
                action,
                subactionPath: XR_NULL_PATH,
            };
            if amp > 0.01 {
                let due = !a.haptic_active[idx]
                    || now_ms.saturating_sub(a.haptic_last_ms[idx]) >= 45
                    || (amp - a.haptic_last_amp[idx]).abs() >= 0.10;
                if due {
                    let vib = XrHapticVibration {
                        ty: XR_TYPE_HAPTIC_VIBRATION,
                        next: ptr::null(),
                        duration: 100_000_000, // 100 ms continuous pulse refreshed every ~45 ms
                        frequency: XR_FREQUENCY_UNSPECIFIED,
                        amplitude: amp,
                    };
                    let r = unsafe {
                        (self.fns.apply_haptic)(
                            self.session,
                            &info,
                            (&vib as *const XrHapticVibration).cast::<XrHapticBaseHeader>(),
                        )
                    };
                    static LOGGED_HAPTIC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !LOGGED_HAPTIC.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        super::vr_log(&format!("vr: first OpenXR haptic pulse (hand={idx}, amp={amp:.2}, xr_res={r})"));
                    }
                    a.haptic_active[idx] = true;
                    a.haptic_last_amp[idx] = amp;
                    a.haptic_last_ms[idx] = now_ms;
                }
            } else if a.haptic_active[idx] {
                unsafe {
                    let _ = (self.fns.stop_haptic)(self.session, &info);
                }
                a.haptic_active[idx] = false;
                a.haptic_last_amp[idx] = 0.0;
                a.haptic_last_ms[idx] = now_ms;
            }
        }
    }
}

fn xr_path(fns: &Functions, instance: XrInstance, s: &str) -> Option<XrPath> {
    let cs = CString::new(s).ok()?;
    let mut path: XrPath = XR_NULL_PATH;
    let r = unsafe { (fns.string_to_path)(instance, cs.as_ptr(), &mut path) };
    (xr_succeeded(r) && path != XR_NULL_PATH).then_some(path)
}

fn init_controller_actions(
    fns: &Functions,
    instance: XrInstance,
    session: XrSession,
    eye_gaze_ext: bool,
) -> Result<ControllerActions, String> {
    let mut set_ci = XrActionSetCreateInfo {
        ty: XR_TYPE_ACTION_SET_CREATE_INFO,
        next: ptr::null(),
        actionSetName: [0; 64],
        localizedActionSetName: [0; 128],
        priority: 0,
    };
    copy_cstr(&mut set_ci.actionSetName, b"larp_gamepad");
    copy_cstr(&mut set_ci.localizedActionSetName, b"LarpCity VR Gamepad");
    let mut set: XrActionSet = XR_NULL_HANDLE;
    let r = unsafe { (fns.create_action_set)(instance, &set_ci, &mut set) };
    if !xr_succeeded(r) || set == XR_NULL_HANDLE {
        return Err(format!("xrCreateActionSet failed: {r}"));
    }

    let make_action = |name: &[u8], loc: &[u8], kind: i32| -> Result<XrAction, String> {
        let mut ci = XrActionCreateInfo {
            ty: XR_TYPE_ACTION_CREATE_INFO,
            next: ptr::null(),
            actionName: [0; 64],
            actionType: kind,
            countSubactionPaths: 0,
            subactionPaths: ptr::null(),
            localizedActionName: [0; 128],
        };
        copy_cstr(&mut ci.actionName, name);
        copy_cstr(&mut ci.localizedActionName, loc);
        let mut act: XrAction = XR_NULL_HANDLE;
        let r = unsafe { (fns.create_action)(set, &ci, &mut act) };
        if !xr_succeeded(r) || act == XR_NULL_HANDLE {
            return Err(format!("xrCreateAction({}) failed: {r}", String::from_utf8_lossy(name)));
        }
        Ok(act)
    };

    let make_space = |action: XrAction, label: &str| -> XrSpace {
        let ci = XrActionSpaceCreateInfo {
            ty: XR_TYPE_ACTION_SPACE_CREATE_INFO,
            next: ptr::null(),
            action,
            subactionPath: XR_NULL_PATH,
            poseInActionSpace: XrPosef::IDENTITY,
        };
        let mut sp: XrSpace = XR_NULL_HANDLE;
        let r = unsafe { (fns.create_action_space)(session, &ci, &mut sp) };
        if xr_succeeded(r) && sp != XR_NULL_HANDLE {
            sp
        } else {
            super::vr_log(&format!("vr: xrCreateActionSpace({label}) failed: {r}"));
            XR_NULL_HANDLE
        }
    };

    let res = (|| -> Result<ControllerActions, String> {
        let left_pose = make_action(b"left_pose", b"Left Hand Pose", XR_ACTION_TYPE_POSE_INPUT)?;
        let right_pose = make_action(b"right_pose", b"Right Hand Aim Pose", XR_ACTION_TYPE_POSE_INPUT)?;
        let left_pointer = make_action(b"left_pointer",b"Left Hand Pointer",XR_ACTION_TYPE_POSE_INPUT).unwrap_or(XR_NULL_HANDLE);
        let left_pointer_space = if left_pointer!=XR_NULL_HANDLE {make_space(left_pointer,"left_pointer")} else {XR_NULL_HANDLE};
        let glove_pose=make_action(b"glove_pose",b"Right Hand Grip Pose",XR_ACTION_TYPE_POSE_INPUT).unwrap_or(XR_NULL_HANDLE);
        let glove_space=if glove_pose!=XR_NULL_HANDLE {make_space(glove_pose,"glove_pose")} else {XR_NULL_HANDLE};
        let left_space = make_space(left_pose, "left_pose");
        let right_space = make_space(right_pose, "right_pose");
        let (eye_gaze_pose, eye_gaze_space) = if eye_gaze_ext {
            match make_action(b"eye_gaze_pose", b"Eye Gaze Pose", XR_ACTION_TYPE_POSE_INPUT) {
                Ok(act) => (act, make_space(act, "eye_gaze_pose")),
                Err(_) => (XR_NULL_HANDLE, XR_NULL_HANDLE),
            }
        } else {
            (XR_NULL_HANDLE, XR_NULL_HANDLE)
        };
        let a = ControllerActions {
            set,
            left_stick: make_action(b"left_stick", b"Left Stick", XR_ACTION_TYPE_VECTOR2F_INPUT)?,
            right_stick: make_action(b"right_stick", b"Right Stick", XR_ACTION_TYPE_VECTOR2F_INPUT)?,
            left_stick_click: make_action(b"left_stick_click", b"Left Stick Click", XR_ACTION_TYPE_BOOLEAN_INPUT)?,
            right_stick_click: make_action(b"right_stick_click", b"Right Stick Click", XR_ACTION_TYPE_BOOLEAN_INPUT)?,
            right_thumbrest: make_action(b"right_thumbrest", b"Right Thumbrest Touch (D-Pad Mod)", XR_ACTION_TYPE_BOOLEAN_INPUT)?,
            left_trigger: make_action(b"left_trigger", b"Left Trigger", XR_ACTION_TYPE_FLOAT_INPUT)?,
            right_trigger: make_action(b"right_trigger", b"Right Trigger", XR_ACTION_TYPE_FLOAT_INPUT)?,
            left_grip: make_action(b"left_grip", b"Left Grip (LB)", XR_ACTION_TYPE_FLOAT_INPUT)?,
            right_grip: make_action(b"right_grip", b"Right Grip (RB)", XR_ACTION_TYPE_FLOAT_INPUT)?,
            btn_a: make_action(b"btn_a", b"A Button", XR_ACTION_TYPE_BOOLEAN_INPUT)?,
            btn_b: make_action(b"btn_b", b"B Button", XR_ACTION_TYPE_BOOLEAN_INPUT)?,
            btn_a_touch: make_action(b"btn_a_touch", b"A Button Touch", XR_ACTION_TYPE_BOOLEAN_INPUT)?,
            btn_b_touch: make_action(b"btn_b_touch", b"B Button Touch", XR_ACTION_TYPE_BOOLEAN_INPUT)?,
            btn_x: make_action(b"btn_x", b"X Button", XR_ACTION_TYPE_BOOLEAN_INPUT)?,
            btn_y: make_action(b"btn_y", b"Y Button", XR_ACTION_TYPE_BOOLEAN_INPUT)?,
            btn_menu: make_action(b"btn_menu", b"Menu Button", XR_ACTION_TYPE_BOOLEAN_INPUT)?,
            left_pose,
            right_pose,
            left_space,
            right_space,
            left_pointer,
            left_pointer_space,
            glove_pose,
            glove_space,
            eye_gaze_pose,
            eye_gaze_space,
            left_haptic: make_action(b"left_haptic", b"Left Controller Haptics", XR_ACTION_TYPE_VIBRATION_OUTPUT)?,
            right_haptic: make_action(b"right_haptic", b"Right Controller Haptics", XR_ACTION_TYPE_VIBRATION_OUTPUT)?,
            haptic_active: [false; 2],
            haptic_last_amp: [0.0; 2],
            haptic_last_ms: [0; 2],
        };

        let suggest = |profile: &str, pairs: &[(XrAction, &str)]| {
            let Some(prof_path) = xr_path(fns, instance, profile) else { return };
            let mut bindings: Vec<XrActionSuggestedBinding> = pairs
                .iter()
                .filter_map(|&(act, p)| xr_path(fns, instance, p).map(|binding| XrActionSuggestedBinding { action: act, binding }))
                .collect();
            if bindings.is_empty() {
                return;
            }
            let original=bindings.len();
            if a.glove_space!=XR_NULL_HANDLE && pairs.iter().any(|(act,_)| *act==a.right_pose)
                && let Some(binding)=xr_path(fns,instance,"/user/hand/right/input/grip/pose") {
                bindings.push(XrActionSuggestedBinding{action:a.glove_pose,binding});
            }
            let with_grips = bindings.len();
            if a.left_pointer_space != XR_NULL_HANDLE && pairs.iter().any(|(act,_)| *act==a.left_pose)
                && let Some(binding) = xr_path(fns,instance,"/user/hand/left/input/aim/pose") {
                bindings.push(XrActionSuggestedBinding{action:a.left_pointer,binding});
            }
            let mut info = XrInteractionProfileSuggestedBinding {
                ty: XR_TYPE_INTERACTION_PROFILE_SUGGESTED_BINDING,
                next: ptr::null(),
                interactionProfile: prof_path,
                countSuggestedBindings: bindings.len() as u32,
                suggestedBindings: bindings.as_ptr(),
            };
            for count in [bindings.len(), with_grips, original] {
                info.countSuggestedBindings = count as u32;
                if xr_succeeded(unsafe { (fns.suggest_bindings)(instance, &info) }) { break; }
            }
        };

        // Oculus / Meta Quest Touch (Quest 1/2/3/Pro, Rift S, Virtual Desktop, AirLink, Steam Link)
        suggest("/interaction_profiles/oculus/touch_controller", &[
            (a.left_stick, "/user/hand/left/input/thumbstick"),
            (a.right_stick, "/user/hand/right/input/thumbstick"),
            (a.left_stick_click, "/user/hand/left/input/thumbstick/click"),
            (a.right_stick_click, "/user/hand/right/input/thumbstick/click"),
            (a.left_trigger, "/user/hand/left/input/trigger/value"),
            (a.right_trigger, "/user/hand/right/input/trigger/value"),
            (a.left_grip, "/user/hand/left/input/squeeze/value"),
            (a.right_grip, "/user/hand/right/input/squeeze/value"),
            (a.btn_a, "/user/hand/right/input/a/click"),
            (a.btn_b, "/user/hand/right/input/b/click"),
            (a.btn_a_touch, "/user/hand/right/input/a/touch"),
            (a.btn_b_touch, "/user/hand/right/input/b/touch"),
            (a.btn_x, "/user/hand/left/input/x/click"),
            (a.btn_y, "/user/hand/left/input/y/click"),
            (a.btn_menu, "/user/hand/left/input/menu/click"),
            (a.right_thumbrest, "/user/hand/right/input/thumbrest/touch"),
            (a.left_pose, "/user/hand/left/input/grip/pose"),
            (a.right_pose, "/user/hand/right/input/aim/pose"),
            (a.left_haptic, "/user/hand/left/output/haptic"),
            (a.right_haptic, "/user/hand/right/output/haptic"),
        ]);

        // Valve Index Controllers (Knuckles)
        suggest("/interaction_profiles/valve/index_controller", &[
            (a.left_stick, "/user/hand/left/input/thumbstick"),
            (a.right_stick, "/user/hand/right/input/thumbstick"),
            (a.left_stick_click, "/user/hand/left/input/thumbstick/click"),
            (a.right_stick_click, "/user/hand/right/input/thumbstick/click"),
            (a.left_trigger, "/user/hand/left/input/trigger/value"),
            (a.right_trigger, "/user/hand/right/input/trigger/value"),
            (a.left_grip, "/user/hand/left/input/squeeze/value"),
            (a.right_grip, "/user/hand/right/input/squeeze/value"),
            (a.btn_a, "/user/hand/right/input/a/click"),
            (a.btn_b, "/user/hand/right/input/b/click"),
            (a.btn_a_touch, "/user/hand/right/input/a/touch"),
            (a.btn_b_touch, "/user/hand/right/input/b/touch"),
            (a.btn_x, "/user/hand/left/input/a/click"),
            (a.btn_y, "/user/hand/left/input/b/click"),
            (a.right_thumbrest, "/user/hand/right/input/trackpad/touch"),
            (a.left_pose, "/user/hand/left/input/grip/pose"),
            (a.right_pose, "/user/hand/right/input/aim/pose"),
            (a.left_haptic, "/user/hand/left/output/haptic"),
            (a.right_haptic, "/user/hand/right/output/haptic"),
        ]);

        // Windows Mixed Reality / HP Reverb G2
        suggest("/interaction_profiles/microsoft/motion_controller", &[
            (a.left_stick, "/user/hand/left/input/thumbstick"),
            (a.right_stick, "/user/hand/right/input/thumbstick"),
            (a.left_stick_click, "/user/hand/left/input/thumbstick/click"),
            (a.right_stick_click, "/user/hand/right/input/thumbstick/click"),
            (a.left_trigger, "/user/hand/left/input/trigger/value"),
            (a.right_trigger, "/user/hand/right/input/trigger/value"),
            (a.left_grip, "/user/hand/left/input/squeeze/click"),
            (a.right_grip, "/user/hand/right/input/squeeze/click"),
            (a.btn_menu, "/user/hand/left/input/menu/click"),
            (a.btn_b, "/user/hand/right/input/menu/click"),
            (a.right_thumbrest, "/user/hand/right/input/trackpad/touch"),
            (a.left_pose, "/user/hand/left/input/grip/pose"),
            (a.right_pose, "/user/hand/right/input/aim/pose"),
            (a.left_haptic, "/user/hand/left/output/haptic"),
            (a.right_haptic, "/user/hand/right/output/haptic"),
        ]);

        // HTC Vive Wands
        suggest("/interaction_profiles/htc/vive_controller", &[
            (a.left_stick, "/user/hand/left/input/trackpad"),
            (a.right_stick, "/user/hand/right/input/trackpad"),
            (a.left_stick_click, "/user/hand/left/input/trackpad/click"),
            (a.right_stick_click, "/user/hand/right/input/trackpad/click"),
            (a.left_trigger, "/user/hand/left/input/trigger/value"),
            (a.right_trigger, "/user/hand/right/input/trigger/value"),
            (a.left_grip, "/user/hand/left/input/squeeze/click"),
            (a.right_grip, "/user/hand/right/input/squeeze/click"),
            (a.btn_menu, "/user/hand/left/input/menu/click"),
            (a.btn_b, "/user/hand/right/input/menu/click"),
            (a.right_thumbrest, "/user/hand/right/input/trackpad/touch"),
            (a.left_pose, "/user/hand/left/input/grip/pose"),
            (a.right_pose, "/user/hand/right/input/aim/pose"),
            (a.left_haptic, "/user/hand/left/output/haptic"),
            (a.right_haptic, "/user/hand/right/output/haptic"),
        ]);

        // Generic OpenXR Simple Controller fallback (poses + triggers/menu)
        suggest("/interaction_profiles/khr/simple_controller", &[
            (a.left_trigger, "/user/hand/left/input/select/click"),
            (a.right_trigger, "/user/hand/right/input/select/click"),
            (a.btn_menu, "/user/hand/left/input/menu/click"),
            (a.left_pose, "/user/hand/left/input/grip/pose"),
            (a.right_pose, "/user/hand/right/input/aim/pose"),
            (a.left_haptic, "/user/hand/left/output/haptic"),
            (a.right_haptic, "/user/hand/right/output/haptic"),
        ]);

        if a.eye_gaze_pose != XR_NULL_HANDLE {
            suggest("/interaction_profiles/ext/eye_gaze_interaction", &[
                (a.eye_gaze_pose, "/user/eyes_ext/input/gaze_ext/pose"),
            ]);
        }

        let attach = XrSessionActionSetsAttachInfo {
            ty: XR_TYPE_SESSION_ACTION_SETS_ATTACH_INFO,
            next: ptr::null(),
            countActionSets: 1,
            actionSets: &a.set,
        };
        let r = unsafe { (fns.attach_action_sets)(session, &attach) };
        if !xr_succeeded(r) {
            return Err(format!("xrAttachSessionActionSets failed: {r}"));
        }
        Ok(a)
    })();

    if res.is_err() {
        unsafe {
            let _ = (fns.destroy_action_set)(set);
        }
    }
    res
}

impl Drop for OpenXrSession {
    fn drop(&mut self) {
        unsafe {
            if let Some(mut q) = self.quad.take() {
                q.images.clear();
                if q.handle != XR_NULL_HANDLE {
                    let _ = (self.fns.destroy_swapchain)(q.handle);
                }
            }
            for e in &mut self.eyes {
                e.images.clear();
                if e.handle != XR_NULL_HANDLE {
                    let _ = (self.fns.destroy_swapchain)(e.handle);
                    e.handle = XR_NULL_HANDLE;
                }
            }
            if let Some(a) = self.actions.take() {
                for (idx, action) in [(0usize, a.left_haptic), (1usize, a.right_haptic)] {
                    if a.haptic_active[idx] && action != XR_NULL_HANDLE {
                        let info = XrHapticActionInfo {
                            ty: XR_TYPE_HAPTIC_ACTION_INFO,
                            next: ptr::null(),
                            action,
                            subactionPath: XR_NULL_PATH,
                        };
                        let _ = (self.fns.stop_haptic)(self.session, &info);
                    }
                }
                if a.left_pointer_space != XR_NULL_HANDLE {
                    let _ = (self.fns.destroy_space)(a.left_pointer_space);
                }
                if a.glove_space!=XR_NULL_HANDLE {
                    let _= (self.fns.destroy_space)(a.glove_space);
                }
                if a.left_space != XR_NULL_HANDLE {
                    let _ = (self.fns.destroy_space)(a.left_space);
                }
                if a.right_space != XR_NULL_HANDLE {
                    let _ = (self.fns.destroy_space)(a.right_space);
                }
                if a.eye_gaze_space != XR_NULL_HANDLE {
                    let _ = (self.fns.destroy_space)(a.eye_gaze_space);
                }
                if a.set != XR_NULL_HANDLE {
                    let _ = (self.fns.destroy_action_set)(a.set);
                }
            }
            if self.view_space != XR_NULL_HANDLE {
                let _ = (self.fns.destroy_space)(self.view_space);
            }
            if self.space != XR_NULL_HANDLE {
                let _ = (self.fns.destroy_space)(self.space);
            }
            if self.session != XR_NULL_HANDLE {
                let _ = (self.fns.destroy_session)(self.session);
            }
            if self.instance != XR_NULL_HANDLE {
                let _ = (self.fns.destroy_instance)(self.instance);
            }
            if !self.module.is_null() {
                FreeLibrary(self.module);
            }
        }
    }
}

fn copy_cstr(dst: &mut [c_char], src: &[u8]) {
    let n = src.len().min(dst.len().saturating_sub(1));
    for i in 0..n {
        dst[i] = src[i] as c_char;
    }
    dst[n] = 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_changes_coalesce_only_due_events_for_running_session() {
        let mut changes = LocalChanges::default();
        let mut cache = None;
        assert!(!changes.schedule(false, XR_REFERENCE_SPACE_TYPE_LOCAL, 1));
        assert!(!changes.schedule(true, 3, 1)); // STAGE
        for at in [70, 30, 30, 29] {
            assert!(changes.schedule(true, XR_REFERENCE_SPACE_TYPE_LOCAL, at));
        }
        assert!(!changes.prepare_views(28, &mut cache));
        assert!(changes.prepare_views(30, &mut cache));
        changes.acknowledge(30);
        assert!(!changes.prepare_views(31, &mut cache));
        assert!(changes.prepare_views(70, &mut cache));
        changes.acknowledge(70);
        assert!(!changes.prepare_views(71, &mut cache));
    }

    #[test]
    fn local_change_drops_old_pose_and_survives_failed_acquisition() {
        let mut changes = LocalChanges::default();
        changes.schedule(true, XR_REFERENCE_SPACE_TYPE_LOCAL, 100);
        let now = std::time::Instant::now();
        let views = [XrView::default(); 2];
        let mut cache = Some((views, now));
        assert!(!changes.prepare_views(99, &mut cache));
        assert!(cache.is_some());
        assert!(changes.prepare_views(100, &mut cache));
        assert!(resolve_dropout_views(&mut cache, false, views, false, false, now).is_none());
        assert!(changes.prepare_views(101, &mut cache));
        let (_, orient, pos) = resolve_dropout_views(&mut cache, true, views, true, false, now).unwrap();
        assert!(orient && !pos);
        changes.acknowledge(101);
        assert!(!changes.prepare_views(102, &mut cache));
    }

    #[test]
    fn wait_overlaps_preparation_without_issuing_extra_frames() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static READY: AtomicU64 = AtomicU64::new(0);
        static CALLS: AtomicU64 = AtomicU64::new(0);
        unsafe extern "system" fn fake_wait(id: XrSession, _: *const XrFrameWaitInfo, out: *mut XrFrameState) -> XrResult {
            CALLS.fetch_add(1, Ordering::Relaxed);
            let start = std::time::Instant::now();
            while READY.load(Ordering::Acquire) != id {
                if start.elapsed().as_secs() > 1 { return -1; }
                std::thread::yield_now();
            }
            unsafe {
                (*out).predictedDisplayTime = id as i64;
                (*out).predictedDisplayPeriod = 13_888_900;
                (*out).shouldRender = (id % 2) as u32;
            }
            XR_SUCCESS
        }
        let mut w = FrameWaiter::new().unwrap();
        for id in 1..=32 {
            let mut attempts = 0;
            let got = w.overlap(fake_wait, id, || {
                attempts += 1;
                if attempts < 2 { return false; }
                READY.store(id, Ordering::Release);
                true
            }).unwrap();
            assert_eq!(attempts, 2);
            assert_eq!(got, (XR_SUCCESS, id as i64, 13_888_900, (id%2) as u32));
        }
        drop(w);
        assert_eq!(CALLS.load(Ordering::Relaxed),32);
    }

    #[test]
    fn openxr_abi_sizes_match_spec() {
        assert_eq!(size_of::<XrPosef>(), 28);
        assert_eq!(size_of::<XrFovf>(), 16);
        assert_eq!(size_of::<XrGraphicsBindingD3D12KHR>(), 32);
        assert_eq!(size_of::<XrSwapchainImageD3D12KHR>(), 24);
        assert_eq!(size_of::<XrEventDataBuffer>(), 4016);
        assert_eq!(XR_TYPE_EVENT_DATA_REFERENCE_SPACE_CHANGE_PENDING, 40);
        assert_eq!(size_of::<XrEventDataReferenceSpaceChangePending>(), 72);
        assert_eq!(align_of::<XrEventDataReferenceSpaceChangePending>(), align_of::<XrEventDataBuffer>());
        assert_eq!(std::mem::offset_of!(XrEventDataReferenceSpaceChangePending, session), 16);
        assert_eq!(std::mem::offset_of!(XrEventDataReferenceSpaceChangePending, referenceSpaceType), 24);
        assert_eq!(std::mem::offset_of!(XrEventDataReferenceSpaceChangePending, changeTime), 32);
        assert_eq!(std::mem::offset_of!(XrEventDataReferenceSpaceChangePending, poseInPreviousSpace), 44);
        assert_eq!(size_of::<XrActionStateBoolean>(), 40);
        assert_eq!(size_of::<XrActionStateFloat>(), 40);
        assert_eq!(size_of::<XrActionStateVector2f>(), 48);
        assert_eq!(size_of::<XrActiveActionSet>(), 16);
        assert_eq!(size_of::<XrActionSpaceCreateInfo>(), 64);
        assert_eq!(size_of::<XrSpaceLocation>(), 56);
        assert_eq!(xr_make_version(1, 0, 34), (1u64 << 48) | 34u64);
    }
}

fn hand_pose(grip:XrPosef, position_valid:bool, orientation_valid:bool,
             pointer:XrPosef, pointer_valid:bool)->Option<XrPosef>{
    if !position_valid || !(orientation_valid || pointer_valid) {return None;}
    let orientation = if pointer_valid {pointer.orientation} else {
        // A grip-only runtime reports the palm axis instead of a pointing ray.
        let k=std::f32::consts::FRAC_1_SQRT_2;
        super::q_mul(grip.orientation,XrQuaternionf{x:-k,y:0.,z:0.,w:k})
    };
    Some(XrPosef{orientation,position:grip.position})
}

#[cfg(test)]
mod hand_pose_tests {
    use super::*;
    #[test]
    fn preserve_palm_origin_and_use_pointer_rotation() {
        let mut grip=XrPosef::IDENTITY;
        grip.position.x=0.24;
        let k=std::f32::consts::FRAC_1_SQRT_2;
        grip.orientation=XrQuaternionf{x:k,y:0.,z:0.,w:k};
        for tracked in [false,true] {
            let pose=hand_pose(grip,true,true,XrPosef::IDENTITY,tracked).unwrap();
            assert_eq!(pose.position.x,0.24);
            let v=super::super::q_rotate(pose.orientation,[0.,0.,-1.]);
            assert!(v[1].abs()<0.0001 && v[2]< -0.9999);
        }
        assert!(hand_pose(grip,false,true,XrPosef::IDENTITY,true).is_none());
        assert!(hand_pose(grip,true,false,XrPosef::IDENTITY,false).is_none());
    }

    #[test]
    fn brief_dropout_reuses_last_valid_views_and_expires_after_limit() {
        let mut cache = None;
        let t0 = std::time::Instant::now();
        let mut good = [XrView::default(); 2];
        good[0].pose.position.x = -0.032;
        good[1].pose.position.x = 0.032;

        // Valid locate caches the views.
        let (v, ov, pv) = resolve_dropout_views(&mut cache, true, good, true, true, t0).unwrap();
        assert!(ov && pv && v[0].pose.position.x == -0.032);

        // Brief dropout (500 ms) reuses cached views instead of snapping to zero.
        let (v2, ov2, pv2) = resolve_dropout_views(
            &mut cache,
            false,
            [XrView::default(); 2],
            false,
            false,
            t0 + std::time::Duration::from_millis(500),
        )
        .unwrap();
        assert!(ov2 && pv2 && v2[0].pose.position.x == -0.032);

        // Extended dropout (> 2 s) returns None on locate failure.
        assert!(resolve_dropout_views(
            &mut cache,
            false,
            [XrView::default(); 2],
            false,
            false,
            t0 + std::time::Duration::from_millis(2500),
        )
        .is_none());
    }
}

/// Bridges brief OpenXR focus/tracking dropouts (< 2 s, e.g. SteamVR overlay notifications)
/// by reusing the last valid head pose instead of snapping to origin or flashing black.
fn resolve_dropout_views(
    last_valid: &mut Option<([XrView; 2], std::time::Instant)>,
    locate_ok: bool,
    mut views: [XrView; 2],
    orient_valid: bool,
    pos_valid: bool,
    now: std::time::Instant,
) -> Option<([XrView; 2], bool, bool)> {
    const MAX_DROPOUT: std::time::Duration = std::time::Duration::from_secs(2);
    if locate_ok && orient_valid && pos_valid {
        *last_valid = Some((views, now));
        return Some((views, true, true));
    }
    if let Some((cached, when)) = *last_valid {
        if now.saturating_duration_since(when) <= MAX_DROPOUT {
            if !locate_ok {
                return Some((cached, true, true));
            }
            for e in 0..2 {
                if !orient_valid {
                    views[e].pose.orientation = cached[e].pose.orientation;
                }
                if !pos_valid {
                    views[e].pose.position = cached[e].pose.position;
                }
            }
            return Some((views, true, true));
        }
    }
    if locate_ok {
        Some((views, orient_valid, pos_valid))
    } else {
        None
    }
}
