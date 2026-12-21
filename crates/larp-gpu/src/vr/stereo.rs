//! D3D12 compute pipeline for VIVR's 3-phase depth-based stereo warp (`vrstereo.hlsl`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::transition;

#[path="hybrid.rs"]
pub(crate) mod hybrid;
const SOURCE: &str = include_str!("vrstereo.hlsl");

// 63 constants + one descriptor table use all 64 root-signature DWORDs.
const CONSTANTS: u32 = 63;
const SRVS: u32 = 9;
const UAVS: u32 = 4;
const TABLE: u32 = SRVS + UAVS;
const TABLES: u32 = 32;

pub(crate) const F_PREDICT:u32=1<<15;
pub(crate) const F_HYBRID: u32 = 1 << 13;
pub(crate) const F_FOLLOW: u32 = 1 << 14;
pub(crate) const F_AFW: u32 = 1 << 12;

pub(super) fn motion_format(fmt: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match fmt {
        DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => Some(DXGI_FORMAT_R16G16_FLOAT),
        DXGI_FORMAT_R32G32_TYPELESS | DXGI_FORMAT_R32G32_FLOAT => Some(DXGI_FORMAT_R32G32_FLOAT),
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        DXGI_FORMAT_R16G16_SNORM | DXGI_FORMAT_R16G16_UNORM => Some(fmt),
        _ => None,
    }
}

pub(crate) const F_HDR: u32 = 1 << 0;
pub(crate) const F_HOLE_MIRROR: u32 = 1 << 1;
pub(crate) const F_CATMULL_ROM: u32 = 1 << 2;
pub(crate) const F_DEPTH_INVERTED: u32 = 1 << 3;
#[allow(dead_code)]
pub(crate) const F_HAS_UI: u32 = 1 << 4;
pub(crate) const F_EDGE_GUIDE: u32 = 1 << 5;
pub(crate) const F_FLAT: u32 = 1 << 6;
pub(crate) const F_OUT_LINEAR: u32 = 1 << 7;
pub(crate) const F_AER: u32 = 1 << 8;
pub(crate) const F_RETICLE: u32 = 1 << 9;
pub(crate) const F_HIDE_UI_CENTER: u32 = 1 << 10;
/// Draw the VR hand markers (`hand_r` / `hand_l`).
pub(crate) const F_HANDS: u32 = 1 << 11;
/// Fill out-of-FOV peripheral edges with a soft dimmed ambient sample (immersive gameplay only;
/// disabled for cutscenes, menus, F10 overlay, and floating theater screens).
pub(crate) const F_AMBIENT_FILL: u32 = 1 << 16;
/// Depth 3D only: `src_r` (t4) holds previous frame color and `old_dep` (t6) holds previous frame
/// depth for hole-only disocclusion reuse. Never set together with `F_AER` / `near_mm` (bits 17..31).
pub(crate) const F_D3D_PRIOR: u32 = 1 << 17;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct StereoConstants {
    pub src_w: u32,
    pub src_h: u32,
    pub rw: u32,
    pub rh: u32,
    pub eye_w: u32,
    pub eye_h: u32,
    pub sx: f32,
    pub sy: f32,
    pub near_z: f32,
    pub k: f32,
    pub cap: f32,
    pub tw: f32,
    pub th: f32,
    pub out_l: f32,
    pub in_l: f32,
    pub top_l: f32,
    pub bot_l: f32,
    pub in_r: f32,
    pub out_r: f32,
    pub top_r: f32,
    pub bot_r: f32,
    pub rot: [f32; 9],
    pub sharp: f32,
    pub white_nits: f32,
    pub gamma_lift: f32,
    pub edge_fade: f32,
    pub roll_rad: f32,
    /// Horizontal tangent (`+right`) of the decoupled VR controller aiming reticle (`F_RETICLE`).
    pub reticle_tx: f32,
    pub flags: u32,
    pub tag_hi: u32,
    pub far_z: f32,
    pub conv_px: f32,
    /// PureDark-style 72/90Hz extrapolative ASW translation (metres, camera-local +X right, +Y up, +Z forward)
    /// for Left eye (`asw_l`) and Right eye (`asw_r`).
    pub asw_l: [f32; 3],
    pub asw_stale_eye: u32,
    pub asw_r: [f32; 3],
    /// Relative quaternion `q_conj(q_r_no_roll) * q_l_no_roll` (`[x, y, z, w]`) so Right eye in AER
    /// also performs exact 3-axis 72/90Hz in-shader TimeWarp directly to `head_q`.
    pub asw_qr: [f32; 4],
    /// Vertical tangent (`+up`) of the decoupled VR controller aiming reticle (`F_RETICLE`).
    pub reticle_ty: f32,
    /// Independent horizontal & vertical half-FOV clamp tangents (`<= tw`, `<= th`) for distortion-free FOV reduction.
    pub clamp_tw: f32,
    pub clamp_th: f32,
    /// HUD/UI scale toward FOV center (`0.45..=1.0`, default `0.68` in VR gameplay).
    pub ui_scale: f32,
    /// Aiming eye split added to each eye's disparity factor (`+0.5` = right eye on the game's
    /// camera, `-0.5` = left eye, `0` = symmetric).
    pub aim_shift: f32,
    /// Right hand in the render pose's head frame, packed halves: `(cx, cy)`, `(cz, tip x)`, `(tip y, tip z)`.
    pub hand_r: [u32; 3],
    /// Left hand centre, packed halves: `(cx, cy)`, `(cz, 0)`.
    pub hand_l: [u32; 2],
    /// Half the distance between the eye poses (metres, unscaled).
    pub eye_half: f32,
    pub afw_baseline: f32,
}
const _: () = assert!(size_of::<StereoConstants>() == CONSTANTS as usize * 4);

struct Shared {
    root: ID3D12RootSignature,
    pso_splat: ID3D12PipelineState,
    pso_warp: ID3D12PipelineState,
    pso_clear: ID3D12PipelineState,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
}

unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

fn shared(device: &ID3D12Device) -> Result<&'static Shared, String> {
    static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();
    SHARED.get_or_init(|| Shared::new(device)).as_ref().map_err(Clone::clone)
}

impl Shared {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, SRVS, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, UAVS, SRVS),
        ];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let (root, views) = unsafe {
            let mut blob = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .map_err(|e| format!("vr stereo root signature serialize failed: {e}"))?;
            let blob = blob.ok_or_else(|| "vr stereo root signature blob empty".to_string())?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature =
                device.CreateRootSignature(0, bytes).map_err(|e| format!("vr stereo CreateRootSignature failed: {e}"))?;
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: TABLES * TABLE,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| format!("vr stereo CreateDescriptorHeap failed: {e}"))?;
            (root, heap)
        };

        let make_pso = |entry: windows::core::PCSTR, label: &str| -> Result<ID3D12PipelineState, String> {
            let bc = crate::host::compile(SOURCE, entry, windows::core::s!("cs_5_1"))
                .map_err(|e| format!("vr stereo shader {label} compile failed: {e}"))?;
            let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bc.as_ptr().cast(), BytecodeLength: bc.len() },
                ..Default::default()
            };
            let res = unsafe { device.CreateComputePipelineState(&pso_desc) };
            std::mem::ManuallyDrop::into_inner(pso_desc.pRootSignature);
            res.map_err(|e| format!("vr stereo PSO {label} failed: {e}"))
        };

        let pso_splat = make_pso(windows::core::s!("CS_Splat"), "CS_Splat")?;
        let pso_warp = make_pso(windows::core::s!("CS_Warp"), "CS_Warp")?;
        let pso_clear = make_pso(windows::core::s!("CS_Clear"), "CS_Clear")?;

        let (cpu, gpu, step) = unsafe {
            (
                views.GetCPUDescriptorHandleForHeapStart().ptr,
                views.GetGPUDescriptorHandleForHeapStart().ptr,
                device.GetDescriptorHandleIncrementSize(kind),
            )
        };
        Ok(Self { root, pso_splat, pso_warp, pso_clear, views, cpu, gpu, step, next: AtomicU32::new(0) })
    }

    fn alloc_table(&self) -> (usize, u64) {
        let idx = self.next.fetch_add(1, Relaxed) % TABLES;
        let off = idx as usize * TABLE as usize * self.step as usize;
        (self.cpu + off, self.gpu + off as u64)
    }
}

/// Depth SRV format compatible with a depth texture's underlying format.
fn depth_srv_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    match fmt {
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS => {
            DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
        }
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => {
            DXGI_FORMAT_R24_UNORM_X8_TYPELESS
        }
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_UNORM => DXGI_FORMAT_R16_UNORM,
        other => other,
    }
}

/// Color SRV format (converting typeless to UNORM where needed).
fn color_srv_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    match fmt {
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        other => other,
    }
}

/// Per-session GPU working resources for stereo warping (`dmap`, `land`, cached eye UAVs).
pub(crate) struct StereoResources {
    pub eye_w: u32,
    pub eye_h: u32,
    pub rw: u32,
    pub rh: u32,
    dmap: ID3D12Resource,
    land: ID3D12Resource,
    land_elems: u32,
    dummy_tex: ID3D12Resource,
    /// Persistent UAV eye textures (resting in `COPY_SOURCE`). Reused on repeated OpenXR frames
    /// when no new game frame arrived, skipping redundant 72/90Hz `CS_Splat` + `CS_Warp` dispatches!
    cache_eyes: [ID3D12Resource; 2],
    tag: u16,
    needs_clear: bool,
    last_splat_key: Option<(u64, u32, u32, u32, u32, u32, u32, u32, u32)>,
    last_warp_key: Option<(u64, u64, [u32; CONSTANTS as usize])>,
}

unsafe impl Send for StereoResources {}

pub(super) fn create_default_resource(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut out: Option<ID3D12Resource> = None;
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut out) }
        .map_err(|e| format!("vr stereo CreateCommittedResource failed: {e}"))?;
    out.ok_or_else(|| "vr stereo CreateCommittedResource returned None".to_string())
}

impl StereoResources {
    // The full-warp key has no provider identity. The very same mailbox
    // pair and head pose can be shown by a different provider after F10.
    pub(super) fn invalidate_cache(&mut self) {
        self.last_warp_key = None;
    }

    pub fn new(
        device: &ID3D12Device,
        eye_w: u32,
        eye_h: u32,
        rw: u32,
        rh: u32,
        need_staging: bool,
        eye_format: DXGI_FORMAT,
    ) -> Result<Self, String> {
        let dmap = create_default_resource(
            device,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: rw.max(1) as u64,
                Height: rh.max(1),
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R32_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        )?;

        let land_elems = 2u32 * eye_w * eye_h;
        let land = create_default_resource(
            device,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: land_elems as u64 * 4,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;

        let dummy_tex = create_default_resource(
            device,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 1,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_NONE,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        )?;

        let _ = need_staging;
        let uav_fmt = match eye_format {
            DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_B8G8R8A8_TYPELESS | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
            DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
            other => other,
        };
        let make_eye = || {
            create_default_resource(
                device,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: eye_w as u64,
                    Height: eye_h,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: uav_fmt,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )
        };
        let cache_eyes = [make_eye()?, make_eye()?];

        Ok(Self {
            eye_w,
            eye_h,
            rw: rw.max(1),
            rh: rh.max(1),
            dmap,
            land,
            land_elems,
            dummy_tex,
            cache_eyes,
            tag: 1,
            needs_clear: true,
            last_splat_key: None,
            last_warp_key: None,
        })
    }

    /// Records the 3-phase VIVR stereo warp into `list`, caching both `dmap`/`land` splats
    /// (keyed by `depth_seq`) and warped eye textures (keyed by `frame_id` + constants) so
    /// repeated 72/90Hz OpenXR frames skip redundant GPU compute work!
    /// `src_color` and `depth` (if `Some`) must be in `NON_PIXEL_SHADER_RESOURCE` state.
    /// `xr_eyes` are the OpenXR swapchain images (in `RENDER_TARGET` state from OpenXR acquire);
    /// on return they are transitioned back to `RENDER_TARGET` for OpenXR release.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        src_color: &ID3D12Resource,
        src_color_r: Option<&ID3D12Resource>,
        depth: Option<&ID3D12Resource>,
        motion: Option<&ID3D12Resource>,
        old_depth: Option<&ID3D12Resource>,
        ui_plane: Option<&ID3D12Resource>,
        real_eyes: Option<[&ID3D12Resource; 2]>,
        xr_eyes: [&ID3D12Resource; 2],
        mut constants: StereoConstants,
        frame_id: u64,
        depth_seq: u64,
    ) -> Result<bool, String> {
        // Compute bit-exact constant snapshot (ignoring `tag_hi`) for full-warp cache check.
        constants.tag_hi = 0;
        let mut const_words = [0u32; CONSTANTS as usize];
        unsafe {
            std::ptr::copy_nonoverlapping(
                std::ptr::from_ref(&constants).cast::<u32>(),
                const_words.as_mut_ptr(),
                CONSTANTS as usize,
            );
        }
        let warp_key = (frame_id, depth_seq, const_words);
        if frame_id != 0 && self.last_warp_key.as_ref() == Some(&warp_key) {
            // Exact cache hit: game frame & shader parameters are unchanged!
            // Skip `CS_Clear`, `CS_Splat`, and `CS_Warp` completely and copy cached eyes directly.
            let [cl, cr] = &self.cache_eyes;
            unsafe {
                list.ResourceBarrier(&[
                    transition(xr_eyes[0], D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST),
                    transition(xr_eyes[1], D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST),
                ]);
                list.CopyResource(xr_eyes[0], cl);
                list.CopyResource(xr_eyes[1], cr);
                list.ResourceBarrier(&[
                    transition(xr_eyes[0], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_RENDER_TARGET),
                    transition(xr_eyes[1], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_RENDER_TARGET),
                ]);
            }
            return Ok(true);
        }

        let sh = shared(device)?;

        let want_splat = (constants.flags & (F_FLAT | F_AER)) == 0 && constants.k > 0.0 && depth.is_some();
        let splat_key = (
            depth_seq,
            constants.rw,
            constants.rh,
            constants.k.to_bits(),
            constants.cap.to_bits(),
            constants.near_z.to_bits(),
            constants.far_z.to_bits(),
            constants.flags & (F_DEPTH_INVERTED | F_FLAT | F_AER),
            // The aiming eye moves where each eye's marks land.
            constants.aim_shift.to_bits(),
        );
        let run_splat = want_splat && (depth_seq == 0 || self.last_splat_key != Some(splat_key));
        if run_splat {
            // Advance 16-bit pair tag only when re-splatting `land`; clear `land` on wrap.
            self.tag = self.tag.wrapping_add(1);
            if self.tag == 0 {
                self.tag = 1;
                self.needs_clear = true;
            }
            self.last_splat_key = Some(splat_key);
        }
        constants.tag_hi = (self.tag as u32) << 16;

        let (cpu_base, gpu_base) = sh.alloc_table();
        let slot = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu_base + (i * sh.step) as usize };

        let src_desc = unsafe { src_color.GetDesc() };
        let src_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: color_srv_format(src_desc.Format),
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        unsafe { device.CreateShaderResourceView(src_color, Some(&src_srv), slot(0)) };

        let dep_res = depth.unwrap_or(&self.dummy_tex);
        let dep_desc = unsafe { dep_res.GetDesc() };
        let dep_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: if depth.is_some() { depth_srv_format(dep_desc.Format) } else { DXGI_FORMAT_R8G8B8A8_UNORM },
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        unsafe { device.CreateShaderResourceView(dep_res, Some(&dep_srv), slot(1)) };

        let ui_res = ui_plane.unwrap_or(&self.dummy_tex);
        let ui_desc = unsafe { ui_res.GetDesc() };
        let ui_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: color_srv_format(ui_desc.Format),
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        unsafe { device.CreateShaderResourceView(ui_res, Some(&ui_srv), slot(2)) };

        let dmap_srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        unsafe { device.CreateShaderResourceView(&self.dmap, Some(&dmap_srv_desc), slot(3)) };

        let src_r_res = src_color_r.unwrap_or(src_color);
        let src_r_desc = unsafe { src_r_res.GetDesc() };
        let src_r_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: color_srv_format(src_r_desc.Format),
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        unsafe { device.CreateShaderResourceView(src_r_res, Some(&src_r_srv), slot(4)) };

        let mv = motion.unwrap_or(&self.dummy_tex);
        let old = old_depth.unwrap_or(&self.dummy_tex);
        unsafe {
            let mut srv = src_srv;
            srv.Format = motion_format(mv.GetDesc().Format).unwrap_or(DXGI_FORMAT_R8G8B8A8_UNORM);
            device.CreateShaderResourceView(mv, Some(&srv), slot(5));
            srv.Format = old_depth.map_or(DXGI_FORMAT_R8G8B8A8_UNORM, |t| depth_srv_format(t.GetDesc().Format));
            device.CreateShaderResourceView(old, Some(&srv), slot(6));
            for (i, tex) in real_eyes.unwrap_or([src_color, src_r_res]).into_iter().enumerate() {
                srv.Format = color_srv_format(tex.GetDesc().Format);
                device.CreateShaderResourceView(tex, Some(&srv), slot(7 + i as u32));
            }
        }

        let dmap_uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
        };
        unsafe { device.CreateUnorderedAccessView(&self.dmap, None, Some(&dmap_uav_desc), slot(SRVS)) };

        let land_uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: self.land_elems,
                    StructureByteStride: 4,
                    ..Default::default()
                },
            },
        };
        unsafe { device.CreateUnorderedAccessView(&self.land, None, Some(&land_uav_desc), slot(SRVS + 1)) };

        let [cl, cr] = &self.cache_eyes;
        for (i, eye_res) in [cl, cr].iter().enumerate() {
            let desc = unsafe { eye_res.GetDesc() };
            let uav_fmt = match desc.Format {
                DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
                DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
                other => other,
            };
            let eye_uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: uav_fmt,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
            };
            unsafe { device.CreateUnorderedAccessView(*eye_res, None, Some(&eye_uav_desc), slot(SRVS + 2 + i as u32)) };
        }

        let uav_barrier = || D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(None),
                }),
            },
        };

        unsafe {
            list.SetDescriptorHeaps(&[Some(sh.views.clone())]);
            list.SetComputeRootSignature(&sh.root);
            list.SetComputeRoot32BitConstants(0, CONSTANTS, std::ptr::from_ref(&constants).cast(), 0);
            list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_base });

            // Phase 2: Clear `land` if needed.
            if self.needs_clear {
                self.needs_clear = false;
                list.SetPipelineState(&sh.pso_clear);
                list.Dispatch((2 * self.eye_w).div_ceil(8), self.eye_h.div_ceil(8), 1);
                let b = uav_barrier();
                list.ResourceBarrier(&[b]);
            }

            // Phase 0: Splat depth into `dmap` + `land` ONLY when depth changed (and not in flat / AER mode).
            // `dmap` rests in `NON_PIXEL_SHADER_RESOURCE`, saving 2 barriers when skipped!
            if run_splat {
                list.ResourceBarrier(&[transition(
                    &self.dmap,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                list.SetPipelineState(&sh.pso_splat);
                list.Dispatch(constants.rw.div_ceil(8), constants.rh.div_ceil(8), 1);
                list.ResourceBarrier(&[
                    transition(&self.dmap, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    uav_barrier(),
                ]);
            }

            // Phase 1: Stereo warp into persistent cached eye UAV textures, then copy to OpenXR swapchain.
            list.ResourceBarrier(&[
                transition(cl, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(cr, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
            list.SetPipelineState(&sh.pso_warp);
            list.Dispatch((2 * self.eye_w).div_ceil(8), self.eye_h.div_ceil(8), 1);
            list.ResourceBarrier(&[
                transition(cl, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
                transition(cr, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
                transition(xr_eyes[0], D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST),
                transition(xr_eyes[1], D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST),
            ]);
            list.CopyResource(xr_eyes[0], cl);
            list.CopyResource(xr_eyes[1], cr);
            list.ResourceBarrier(&[
                transition(xr_eyes[0], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_RENDER_TARGET),
                transition(xr_eyes[1], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_RENDER_TARGET),
            ]);
        }
        self.last_warp_key = Some(warp_key);
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vrstereo_hlsl_compiles_all_three_entry_points() {
        for (entry, name) in [
            (windows::core::s!("CS_Splat"), "CS_Splat"),
            (windows::core::s!("CS_Warp"), "CS_Warp"),
            (windows::core::s!("CS_Clear"), "CS_Clear"),
        ] {
            let bc = crate::host::compile(SOURCE, entry, windows::core::s!("cs_5_1"))
                .unwrap_or_else(|e| panic!("vrstereo.hlsl {name} failed to compile: {e}"));
            assert!(!bc.is_empty(), "{name} produced empty bytecode");
        }
    }

    #[test]
    #[ignore]
    fn bench_vr_stereo_gpu() {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;

        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.expect("D3D12CreateDevice");
        let device = device.unwrap();

        let qdesc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        };
        let queue: ID3D12CommandQueue = unsafe { device.CreateCommandQueue(&qdesc) }.expect("queue");
        let alloc: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.expect("alloc");
        let list: ID3D12GraphicsCommandList = unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None) }.expect("list");
        unsafe { list.Close().unwrap() };
        let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("fence");
        let event = unsafe { windows::Win32::System::Threading::CreateEventW(None, false, false, None) }.expect("event");

        let (src_w, src_h) = (5632u32, 4224u32);
        let (rw, rh) = (3264u32, 2448u32);
        let (eye_w, eye_h) = (3600u32, 3336u32);

        let make_tex = |w: u32, h: u32, fmt: DXGI_FORMAT, state: D3D12_RESOURCE_STATES| {
            create_default_resource(
                &device,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: w as u64,
                    Height: h,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: fmt,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: if state == D3D12_RESOURCE_STATE_RENDER_TARGET {
                        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
                    } else {
                        D3D12_RESOURCE_FLAG_NONE
                    },
                    ..Default::default()
                },
                state,
            )
            .expect("tex")
        };

        let src_l = make_tex(src_w, src_h, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        let src_r = make_tex(src_w, src_h, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        let dep = make_tex(rw, rh, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        let mv = make_tex(rw, rh, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        let ui = make_tex(3840, 2160, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        let xr_l = make_tex(eye_w, eye_h, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_STATE_RENDER_TARGET);
        let xr_r = make_tex(eye_w, eye_h, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_STATE_RENDER_TARGET);

        let mut stereo = StereoResources::new(&device, eye_w, eye_h, rw, rh, false, DXGI_FORMAT_R8G8B8A8_UNORM).expect("stereo");
        let base = StereoConstants {
            src_w,
            src_h,
            rw,
            rh,
            eye_w,
            eye_h,
            sx: src_w as f32 / rw as f32,
            sy: src_h as f32 / rh as f32,
            near_z: 0.05,
            k: 85.0,
            cap: 128.0,
            tw: 1.12,
            th: 0.84,
            out_l: 1.0,
            in_l: 0.85,
            top_l: 0.95,
            bot_l: 0.95,
            in_r: 0.85,
            out_r: 1.0,
            top_r: 0.95,
            bot_r: 0.95,
            rot: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            sharp: 0.30,
            white_nits: 250.0,
            gamma_lift: 1.0,
            edge_fade: 3.0_f32.to_radians(),
            roll_rad: 0.0,
            reticle_tx: 0.0,
            flags: F_DEPTH_INVERTED | F_HOLE_MIRROR | F_EDGE_GUIDE | F_HAS_UI,
            tag_hi: 0,
            far_z: 10000.0,
            conv_px: 0.0,
            asw_l: [0.0; 3],
            asw_stale_eye: 2,
            asw_r: [0.0; 3],
            asw_qr: [0.0, 0.0, 0.0, 1.0],
            reticle_ty: 0.0,
            clamp_tw: 1.12,
            clamp_th: 0.84,
            ui_scale: 1.0,
            aim_shift: 0.0,
            hand_r: [0; 3],
            hand_l: [0; 2],
            eye_half: 0.032,
            afw_baseline: 0.064,
        };

        if let Ok(limit) = std::env::var("LARP_TEST_FINAL_NEAR") {
            let mm = limit.parse::<u32>().unwrap();
            let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
            let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
            let copy = D3D12_RESOURCE_STATE_COPY_SOURCE;
            let rgb = | | make_tex(src_w,src_h,DXGI_FORMAT_R8G8B8A8_UNORM,rt);
            let (a,b,generated) = (rgb(),rgb(),rgb());
            let z = make_tex(rw,rh,DXGI_FORMAT_R32_FLOAT,rt);
            let prior = make_tex(rw,rh,DXGI_FORMAT_R32_FLOAT,rt);
            let mut c = base;
            c.flags = F_AER | F_AFW | F_DEPTH_INVERTED | (mm << 17);
            unsafe {
                alloc.Reset().unwrap();
                list.Reset(&alloc,None).unwrap();
                let heap:ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC{
                    Type:D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors:5,..Default::default()
                }).unwrap();
                let mut handle = heap.GetCPUDescriptorHandleForHeapStart();
                for (tex,color) in [(&a,[1.,0.,0.,1.]),(&b,[0.,1.,0.,1.]),(&generated,[0.,0.,1.,1.]),
                    (&z,[0.001;4]),(&prior,[0.0625;4])] {
                    device.CreateRenderTargetView(tex,None,handle);
                    list.ClearRenderTargetView(handle,&color,None);
                    list.ResourceBarrier(&[transition(tex,rt,read)]);
                    handle.ptr += device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
                }
                stereo.record(&device,&list,&generated,Some(&generated),Some(&z),None,Some(&prior),None,
                    Some([&a,&b]),[&xr_l,&xr_r],c,0,1).unwrap();
                let out = [&xr_l,&xr_r].map(|t| {
                    list.ResourceBarrier(&[transition(t,rt,copy)]);
                    crate::capture::read_back(&device,&list,t).unwrap()
                });
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                queue.Signal(&fence,1).unwrap();
                fence.SetEventOnCompletion(1,Default::default()).unwrap();
                for (eye,(buf,fp)) in out.into_iter().enumerate() {
                    let mut p = std::ptr::null_mut();
                    buf.Map(0,None,Some(&mut p)).unwrap();
                    let row = p.cast::<u8>().add(fp.Offset as usize + fp.Footprint.RowPitch as usize * (eye_h/2) as usize);
                    let pixel = *row.cast::<u32>().add((eye_w/2) as usize) & 0xffffff;
                    buf.Unmap(0,None);
                    // The prior silhouette is 0.8 m away. Farther pixels keep the generated blue.
                    assert_eq!(pixel, if mm >= 800 { [0xff,0xff00][eye] } else { 0xff0000 });
                }
                windows::Win32::Foundation::CloseHandle(event).unwrap();
            }
            return;
        }

        if std::env::var_os("LARP_TEST_RETICLE").is_some() {
            // Synthetic white HUD over black. Check both eye textures after composition.
            let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
            let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
            let copy = D3D12_RESOURCE_STATE_COPY_SOURCE;
            let white = make_tex(512,512,DXGI_FORMAT_R8G8B8A8_UNORM,rt);
            let black = make_tex(src_w,src_h,DXGI_FORMAT_R8G8B8A8_UNORM,rt);
            let mut c = base;
            let idle = std::env::var_os("LARP_IDLE").is_some();
            let model = std::env::var_os("LARP_MODEL").is_some();
            c.flags = F_HIDE_UI_CENTER | F_HAS_UI | F_AER;
            if !idle { c.flags |= F_RETICLE; }
            let yaw = if std::env::var_os("LARP_TEST_PREDICT").is_some(){
                c.flags |= F_PREDICT | F_AFW;
                c.asw_r[0]=0.025;
                0.025
            }else{0.};
            let (x,y) = if std::env::var_os("LARP_OFFSET").is_some() { (0.28f32,-0.18f32) } else { (0.,0.) };
            c.reticle_tx = x;
            c.reticle_ty = y;
            // Perturb the scene independently of the display-space pointer.
            let (s,k) = (if model {0.0f32} else {0.045f32}).sin_cos();
            c.rot = [k,0.,s,0.,1.,0.,-s,0.,k];
            unsafe {
                alloc.Reset().unwrap();
                list.Reset(&alloc,None).unwrap();
                let heap:ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC{
                    Type:D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors:2,..Default::default()
                }).unwrap();
                let mut handle = heap.GetCPUDescriptorHandleForHeapStart();
                for (tex,color) in [(&white,[1.;4]),(&black,[0.,0.,0.,1.])] {
                    device.CreateRenderTargetView(tex,None,handle);
                    list.ClearRenderTargetView(handle,&color,None);
                    list.ResourceBarrier(&[transition(tex,rt,read)]);
                    handle.ptr += device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
                }
                stereo.record(&device,&list,&black,Some(&black),Some(&dep),None,None,Some(&white),None,[&xr_l,&xr_r],c,42,42).unwrap();
                let out = [&xr_l,&xr_r].map(|t| {
                    list.ResourceBarrier(&[transition(t,rt,copy)]);
                    crate::capture::read_back(&device,&list,t).unwrap()
                });
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                queue.Signal(&fence,1).unwrap();
                fence.SetEventOnCompletion(1,Default::default()).unwrap();
                for (eye,(buf,fp)) in out.into_iter().enumerate() {
                    let mut p = std::ptr::null_mut();
                    buf.Map(0,None,Some(&mut p)).unwrap();
                    let row = |j:usize| std::slice::from_raw_parts(p.cast::<u8>().add(fp.Offset as usize +
                        fp.Footprint.RowPitch as usize * j).cast::<u32>(),eye_w as usize);
                    let center = (if eye==0 {1.0} else {0.85}) * eye_w as f32 / 1.85;
                    let dx = if eye==0 {0.0026} else {-0.0026};
                    let target=(x+dx-yaw)/(1.+yaw*(x+dx));
                    let projected = (k*target+s)/(k-s*target);
                    let px = (center + projected * eye_w as f32 / 1.85) as usize;
                    let py = ((0.95-y/(k-s*(x+dx)))*eye_h as f32/1.9) as usize;
                    let pixel = row(py)[px];
                    let middle = row(eye_h as usize/2);
                    let i = center as usize;
                    println!("eye {eye} pixel {px},{py} rgba={pixel:x}");
                    if !idle {
                        assert!(pixel&255 > 240 && (pixel>>8)&255 < 15 && (pixel>>16)&255 < 15);
                        let edge = row(py)[px+22];
                        assert!(edge&255 <= (edge>>8)&255);
                    } else {
                        assert_eq!(middle[i]&0xffffff,0);
                    }
                    assert_eq!(middle[i+60]&0xffffff,0);
                    assert_eq!(middle[i+360]&0xffffff,0xffffff);
                    if x != 0. {assert_eq!(middle[i]&0xffffff,0);}
                    buf.Unmap(0,None);
                }
                windows::Win32::Foundation::CloseHandle(event).unwrap();
            }
            return;
        }
        let mut fval = 0u64;
        let mut run_case = |label: &str, c: StereoConstants, use_r: bool, vary_frame: bool, vary_depth: bool| {
            let iters = 40u64;
            let afw = c.flags & F_AFW != 0;
            // Warmup 5 iterations
            for i in 0..5u64 {
                unsafe {
                    alloc.Reset().unwrap();
                    list.Reset(&alloc, None).unwrap();
                }
                let fid = if vary_frame { 1000 + fval + i } else { 999 };
                let dseq = if vary_depth { 1000 + fval + i } else { 999 };
                stereo.record(&device, &list, &src_l, use_r.then_some(&src_r), Some(&dep), afw.then_some(&mv), afw.then_some(&dep), Some(&ui), None, [&xr_l, &xr_r], c, fid, dseq).unwrap();
                unsafe {
                    list.Close().unwrap();
                    let cl = list.cast().unwrap();
                    queue.ExecuteCommandLists(&[Some(cl)]);
                    fval += 1;
                    queue.Signal(&fence, fval).unwrap();
                    fence.SetEventOnCompletion(fval, event).unwrap();
                    windows::Win32::System::Threading::WaitForSingleObject(event, 5000);
                }
            }
            let t0 = std::time::Instant::now();
            let mut hits = 0u64;
            for i in 0..iters {
                unsafe {
                    alloc.Reset().unwrap();
                    list.Reset(&alloc, None).unwrap();
                }
                let fid = if vary_frame { 2000 + fval + i } else { 999 };
                let dseq = if vary_depth { 2000 + fval + i } else { 999 };
                if stereo.record(&device, &list, &src_l, use_r.then_some(&src_r), Some(&dep), afw.then_some(&mv), afw.then_some(&dep), Some(&ui), None, [&xr_l, &xr_r], c, fid, dseq).unwrap() {
                    hits += 1;
                }
                unsafe {
                    list.Close().unwrap();
                    let cl = list.cast().unwrap();
                    queue.ExecuteCommandLists(&[Some(cl)]);
                    fval += 1;
                    queue.Signal(&fence, fval).unwrap();
                    fence.SetEventOnCompletion(fval, event).unwrap();
                    windows::Win32::System::Threading::WaitForSingleObject(event, 5000);
                }
            }
            let ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;
            println!("BENCH {label:<42}: {ms:6.3} ms/frame (cache_hits={hits}/{iters})");
        };

        let mut c_d3d_cr = base;
        c_d3d_cr.flags |= F_CATMULL_ROM;
        run_case("Depth 3D (Splat+Warp, Catmull-Rom 9-tap)", c_d3d_cr, false, true, true);
        run_case("Depth 3D (Splat+Warp, Fast Bilinear)", base, false, true, true);
        run_case("Depth 3D (Splat-Cached, Warp Only)", base, false, true, false);

        let mut c_aer_cr = base;
        c_aer_cr.flags = F_AER | F_HAS_UI | F_CATMULL_ROM;
        run_case("Synced/AER (Warp, Catmull-Rom 9-tap)", c_aer_cr, true, true, false);

        let mut c_aer_fast = base;
        c_aer_fast.flags = F_AER | F_HAS_UI;
        run_case("Synced/AER (Warp, Fast Bilinear)", c_aer_fast, true, true, false);
        let mut afw = c_aer_fast;
        afw.flags |= F_AFW;
        afw.conv_px = 1.0;
        afw.aim_shift = 1.0;
        afw.asw_stale_eye = 0;
        run_case("AFW (Bilinear)", afw, true, true, true);
        afw.flags |= F_HYBRID;
        run_case("Native AFW hybrid", afw, true, true, true);
        afw.asw_stale_eye = 2;
        afw.flags |= F_FOLLOW;
        afw.ui_scale=f32::from_bits(super::super::pack_f16x2(0.05,0.03));
        run_case("Reconstructed pair + HUD", afw, true, true, true);
        run_case("Repeated OpenXR Frame (Exact Cache Hit)", c_aer_fast, true, false, false);
    }
}
