//! D3D12 readback of the same-eye field before DLSS. No vehicle guides.
use super::*;
use crate::host::transition;
use std::mem::ManuallyDrop;
use windows::Win32::Foundation::RECT;

const SIDE: u32 = 64;
const PITCH: u32 = SIDE * 4;
const STRIDE: u64 = (PITCH * SIDE) as u64;
const STEP: f32 = 0.25;
const IPD: f32 = 0.064;
static FRAME: AtomicU32 = AtomicU32::new(0);

fn camera() -> Option<crate::dlssfg::Camera> {
    let n = FRAME.load(Relaxed);
    let eye = n & 1;
    Some(crate::dlssfg::Camera {
        matrix: [
            [1., 0., 0., 0.],
            [0., 1., 0., 0.],
            [0., 0., 1., 0.],
            [IPD * eye as f32, 0., -STEP * n as f32, 1.],
        ],
        near: f32::from_bits((0.1_f32.to_bits() & !127) | (2 * n + eye)),
        far: 1000.,
        fov_degrees: 90.,
        aspect: 1.,
    })
}

#[test]
#[ignore = "D3D12 hardware, run alone with a fresh camera source"]
fn scene_recovery_gpu() {
    // SAFETY: select Agility before the first device in this test process.
    unsafe {
        let mut sdk: Option<ID3D12SDKConfiguration> = None;
        D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut sdk).unwrap();
        if let Err(e) = sdk.unwrap().SetSDKVersion(620, s!(".\\D3D12\\")) {
            eprintln!("Using system D3D12 runtime: {e}");
        }
    }
    crate::dlssfg::set_camera_source(camera);
    crate::vr::set_in_vehicle(false);
    crate::vr::set_third_person_active(true);
    for (mode, framework) in [(2, 0), (5, 1), (8, 0)] {
        crate::vr::set_stereo_mode(mode);
        crate::vr::set_reconstruction_framework(framework);
        let off = capture(false);
        let on = capture(true);
        for eye in 0..2 {
            let [attached, lateral, blocked, world] = on[eye];
            println!("mode={mode} eye={eye} off={:?} on={:?}", off[eye], on[eye]);
            assert!(off[eye][0][1].abs() > 0.5, "baseline must reproduce false vertical motion");
            assert!(attached[0].abs() < 0.01 && attached[1].abs() < 0.01);
            assert!((lateral[0] - 0.5).abs() < 0.01 && lateral[1].abs() < 0.01);
            // The foreground blocker is present in the intervening render of eye 0 only.
            if eye == 0 { assert_eq!(blocked, off[eye][2]); }
            assert_eq!(world, off[eye][3]);
            let z = 3. + (1 - eye) as f32 * STEP;
            let zoom = -2. * STEP / (z + 2. * STEP);
            assert!((world[0] + 23.5 * zoom).abs() < 0.05 && (world[1] - 24.5 * zoom).abs() < 0.05);
        }
    }
}

fn capture(enabled: bool) -> [[[f32; 2]; 4]; 2] {
    crate::vr::set_aer_motion_recovery(enabled);
    let host = crate::host::offline_host().unwrap();
    let dev = &host.device;
    let cmds = host.new_list().unwrap();
    let list = &cmds.list;
    let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
    let copy = D3D12_RESOURCE_STATE_COPY_SOURCE;
    let target = |format| {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: SIDE.into(), Height: SIDE,
            DepthOrArraySize: 1, MipLevels: 1, Format: format, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..Default::default()
        };
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: the single-sample color formats support rendering and SRV access.
        unsafe { dev.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            D3D12_HEAP_FLAG_NONE, &desc, rt, None, &mut r,
        ) }.unwrap();
        r.unwrap()
    };
    let depth = target(DXGI_FORMAT_R32_FLOAT);
    let mv = target(DXGI_FORMAT_R16G16_FLOAT);
    // SAFETY: resources are retained through completion. Two RG16F readbacks
    // use 256-byte rows and distinct aligned offsets in one mapped buffer.
    unsafe {
        let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 2, ..Default::default()
        }).unwrap();
        let zd = heap.GetCPUDescriptorHandleForHeapStart();
        let mut vd = zd;
        vd.ptr += dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
        dev.CreateRenderTargetView(&depth, None, zd);
        dev.CreateRenderTargetView(&mv, None, vd);
        let mut rb: Option<ID3D12Resource> = None;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 2 * STRIDE, Height: 1,
            DepthOrArraySize: 1, MipLevels: 1, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default()
        };
        dev.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut rb,
        ).unwrap();
        let rb = rb.unwrap();
        for n in 0..6 {
            FRAME.store(n, Relaxed);
            let cam = camera().unwrap();
            let zbuf = |z: f32| cam.near * (cam.far / z - 1.) / (cam.far - cam.near);
            let dx = if n & 1 == 0 { -IPD } else { IPD } * 32.;
            let stripe = |top| RECT { left: 0, top, right: 64, bottom: top + 16 };
            if n > 0 {
                list.ResourceBarrier(&[transition(&depth, read, rt), transition(&mv, read, rt)]);
            }
            list.ClearRenderTargetView(zd, &[zbuf(3.), 0., 0., 0.], None);
            list.ClearRenderTargetView(vd, &[dx / 3., 0., 0., 0.], None);
            list.ClearRenderTargetView(vd, &[dx / 3. + 0.25, 0., 0., 0.], Some(&[stripe(16)]));
            if n == 3 {
                list.ClearRenderTargetView(zd, &[zbuf(1.), 0., 0., 0.], Some(&[stripe(32)]));
                list.ClearRenderTargetView(vd, &[8., 2., 0., 0.], Some(&[stripe(32)]));
            }
            // Bottom band: a world-fixed plane. Project its points into the
            // preceding eye, including both the IPD and the forward travel.
            let z = 3. + (5 - n) as f32 * STEP;
            list.ClearRenderTargetView(zd, &[zbuf(z), 0., 0., 0.], Some(&[stripe(48)]));
            for y in 48..64 {
                for x in 0..64 {
                    let vx = (dx - (x as f32 - 31.5) * STEP) / (z + STEP);
                    let vy = -(y as f32 - 31.5) * STEP / (z + STEP);
                    let rect = RECT { left: x, top: y, right: x + 1, bottom: y + 1 };
                    list.ClearRenderTargetView(vd, &[vx, vy, 0., 0.], Some(&[rect]));
                }
            }
            list.ResourceBarrier(&[transition(&depth, rt, read), transition(&mv, rt, read)]);
            let result = fix(
                &cmds, &depth, &mv, [SIDE, SIDE], [1., 1.], [cam.near, cam.far],
                cam.fov_degrees.to_radians(), true, n == 0, true, [0., 0.], false, false,
            );
            if n < 4 { continue; }
            let (eye, base, guide) = result.unwrap();
            assert_eq!(eye, (n & 1) as usize);
            assert!(guide.as_ref().and_then(|g| g.cabin.as_ref()).is_none());
            let mut from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(base.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let mut to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(rb.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: eye as u64 * STRIDE, Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R16G16_FLOAT, Width: SIDE, Height: SIDE, Depth: 1, RowPitch: PITCH,
                    },
                } },
            };
            list.ResourceBarrier(&[transition(&base, read, copy)]);
            list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            list.ResourceBarrier(&[transition(&base, copy, read)]);
            ManuallyDrop::drop(&mut from.pResource);
            ManuallyDrop::drop(&mut to.pResource);
        }
        list.Close().unwrap();
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        host.run_own(list, &fence, 1).unwrap();
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
        assert_eq!(fence.GetCompletedValue(), 1);
        let mut p = std::ptr::null_mut();
        rb.Map(0, None, Some(&mut p)).unwrap();
        let data = std::array::from_fn(|eye| std::array::from_fn(|i| {
            let offset = eye * STRIDE as usize + (8 + 16 * i) * PITCH as usize + 8 * 4;
            let ptr = p.cast::<u8>().add(offset).cast::<u16>();
            [f16_to_f32(*ptr), f16_to_f32(*ptr.add(1))]
        }));
        rb.Unmap(0, None);
        data
    }
}
