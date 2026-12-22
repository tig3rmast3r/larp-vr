// Hardware regression for the actual SR dispatch, including pose stamps,
// cache ping-pong and the field shared with Alternate Hybrid.
use super::*;
use std::mem::ManuallyDrop;
use windows::core::Interface;

const W: u32 = 64;
const H: u32 = 48;
static FRAME: AtomicU32 = AtomicU32::new(0);
static TURN: AtomicU32 = AtomicU32::new(0);
static STEP: AtomicU32 = AtomicU32::new(0);

fn camera() -> Option<crate::dlssfg::Camera> {
    let n = FRAME.load(Relaxed);
    let eye = n & 1;
    let turn = f32::from_bits(TURN.load(Relaxed));
    let travel = f32::from_bits(STEP.load(Relaxed));
    let (sin, cos) = (turn * n as f32).sin_cos();
    let eye_x = 0.064 * eye as f32;
    // Drive along an arc. Rotate the stereo baseline with the vehicle.
    let (x, z) = if turn == 0. {
        (eye_x, -travel * n as f32)
    } else {
        let radius = travel / turn;
        (radius * (1. - cos) + eye_x * cos, (eye_x - radius) * sin)
    };
    Some(crate::dlssfg::Camera {
        matrix: [
            [cos, 0., sin, 0.],
            [0., 1., 0., 0.],
            [-sin, 0., cos, 0.],
            [x, 0., z, 1.],
        ],
        near: f32::from_bits((0.1_f32.to_bits() & !127) | (2 * n + eye)),
        far: 1000.,
        fov_degrees: 90.,
        aspect: if turn == 0. { W as f32 / H as f32 } else { 1.2 },
    })
}

#[test]
#[ignore = "D3D12 hardware, run in a separate process with a fresh camera source"]
fn cabin_same_eye_gpu() {
    // Select the bundled Agility SDK before the first device in this test process.
    unsafe {
        let mut sdk: Option<ID3D12SDKConfiguration> = None;
        D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut sdk).unwrap();
        if let Err(e) = sdk.unwrap().SetSDKVersion(620, s!(".\\D3D12\\")) {
            eprintln!("Agility override unavailable, testing the system D3D12 runtime: {e}");
        }
    }
    crate::dlssfg::set_camera_source(camera);
    // A fixed cabin plane at ~0.8 m crosses the static depth gate
    // around 0.032 m per render. Both sides must remain stationary.
    for step in [0., 0.015, 0.030, 0.031, 0.033, 0.035, 0.060, 0.14, 0.25] {
        check_motion(step, 0.125, 0.);
    }
    check_motion(0.14, 0.125, 0.75); // genuine local motion
    check_motion(0.25, 0.025, 0.); // distant scenery keeps its original field
    for degrees in [-2_f32, -1., -0.5, -0.25, 0.25, 0.5, 1., 2.] {
        TURN.store(degrees.to_radians().to_bits(), Relaxed);
        for drift in [0., 2.5, -2.5] {
            check_motion(0.25, 0.125, drift);
        }
    }
}

fn check_motion(step: f32, z: f32, local: f32) {
    STEP.store(step.to_bits(), Relaxed);
    let degrees = f32::from_bits(TURN.load(Relaxed)).to_degrees();
    let turning = degrees != 0.;
    let (width, height) = if turning { (768u32, 640u32) } else { (W, H) };
    let pitch = width * 4;
    let disparity = if turning { 26. } else { 2. };
    let host = crate::host::offline_host().unwrap();
    let dev = &host.device;
    let cmds = host.new_list().unwrap();
    let list = &cmds.list;
    let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
    let copy = D3D12_RESOURCE_STATE_COPY_SOURCE;
    let tex = |format| {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: width.into(), Height: height,
            DepthOrArraySize: 1, MipLevels: 1, Format: format, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..Default::default()
        };
        let mut res: Option<ID3D12Resource> = None;
        unsafe { dev.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, rt, None, &mut res) }.unwrap();
        res.unwrap()
    };
    let depth = tex(DXGI_FORMAT_R32_FLOAT);
    let mv = [tex(DXGI_FORMAT_R16G16_FLOAT), tex(DXGI_FORMAT_R16G16_FLOAT)];
    // SAFETY: all resources remain in scope through the fence. Each
    // RG16F row is aligned to 256 bytes. Read controls after completion.
    unsafe {
        let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 3, ..Default::default()
        }).unwrap();
        for (i, t) in [&depth, &mv[0], &mv[1]].into_iter().enumerate() {
            let mut handle = heap.GetCPUDescriptorHandleForHeapStart();
            handle.ptr += i * dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            dev.CreateRenderTargetView(t, None, handle);
            let x = [z, -disparity, disparity + local][i];
            list.ClearRenderTargetView(handle, &[x, 0., 0., 0.], None);
            if turning && i > 0 {
                // In the intervening eye hide a patch of the dashboard.
                // Its current pixel and the centre control remain visible.
                let a = width as i32 / 6 + if i == 1 { 26 } else { -26 };
                let b = height as i32 * 3 / 4;
                let mask = windows::Win32::Foundation::RECT { left: a - 7, top: b - 7, right: a + 8, bottom: b + 8 };
                list.ClearRenderTargetView(handle, &[65504., 0., 0., 0.], Some(&[mask]));
            }
            list.ResourceBarrier(&[transition(t, rt, read)]);
        }
        let mut rb: Option<ID3D12Resource> = None;
        let stride = u64::from(height) * u64::from(pitch);
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: stride * 16, Height: 1,
            DepthOrArraySize: 1, MipLevels: 1, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default()
        };
        dev.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut rb,
        ).unwrap();
        let rb = rb.unwrap();
        let mut count = 0;
        for n in 0..=21 {
            FRAME.store(n, Relaxed);
            // Alternate Hybrid, Alternate OFA, AFW, OSR, then Kestrel.
            // Each camera change forces two warm-up frames on return.
            crate::vr::set_stereo_mode(match n { 0..=10 => 8, 11..=15 => 2, 16..=20 => 5, _ => 6 });
            crate::vr::set_reconstruction_framework(u32::from(n >= 16));
            crate::vr::set_in_vehicle(n != 11);
            crate::vr::set_third_person_active(n == 6);
            crate::vr::set_in_cutscene(n == 16);
            crate::vr::framegen::set_alternate_mode(if n < 6 { 1 } else { 2 }, n < 6);
            let cam = camera().unwrap();
            let result = fix(
                &cmds, &depth, &mv[(n & 1) as usize], [width, height], [1., 1.], [cam.near, cam.far],
                cam.fov_degrees.to_radians(), true, n == 0, true, [0., 0.], false, false,
            );
            let expected = matches!(n, 4 | 5 | 9 | 10 | 14 | 15 | 19 | 20);
            let Some((_, base, guide)) = result else {
                assert!(n < 2, "frame {n}");
                continue;
            };
            let sr = sr_input(&base, guide.as_ref());
            assert_eq!(sr.as_raw() != base.as_raw(), expected, "frame {n}");
            if expected {
                assert_eq!(sr.as_raw(), guide.as_ref().unwrap().cabin.as_ref().unwrap().as_raw());
                for src in [&base, sr] {
                    let mut from = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: ManuallyDrop::new(Some(src.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    let fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: count * stride, Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R16G16_FLOAT, Width: width, Height: height, Depth: 1, RowPitch: pitch,
                        },
                    };
                    let mut to = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: ManuallyDrop::new(Some(rb.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp },
                    };
                    list.ResourceBarrier(&[transition(src, read, copy)]);
                    list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                    list.ResourceBarrier(&[transition(src, copy, read)]);
                    ManuallyDrop::drop(&mut from.pResource);
                    ManuallyDrop::drop(&mut to.pResource);
                    count += 1;
                }
            }
        }
        list.Close().unwrap();
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        host.run_own(list, &fence, 1).unwrap();
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
        assert_eq!(fence.GetCompletedValue(), 1);
        assert_eq!(count, 16);
        let mut p = std::ptr::null_mut();
        rb.Map(0, None, Some(&mut p)).unwrap();
        let mut base = [0.; 2];
        for n in 0..count {
            let ptr = p.cast::<u8>().add((n * stride + stride / 2 + u64::from(width * 2)) as usize).cast::<u16>();
            let xy = [f16_to_f32(*ptr), f16_to_f32(*ptr.add(1))];
            if n % 2 == 0 {
                base = xy;
                continue;
            }
            if turning {
                let offset = pitch * (height * 3 / 4) + (width / 6) * 4;
                let edge = p.cast::<u8>().add((n * stride + u64::from(offset)) as usize).cast::<u16>();
                let hidden = [f16_to_f32(*edge), f16_to_f32(*edge.add(1))];
                println!("turn={degrees} drift={local} sample={} visible={xy:?} hidden={hidden:?}", n / 2);
                assert_eq!(xy, [local, 0.]);
                assert!((hidden[0] - local).abs() < 0.05 && hidden[1].abs() < 0.05);
                continue;
            }
            println!("step={step} depth={z} local={local} sample={} base={base:?} sr={xy:?}", n / 2);
            if z < 0.05 {
                assert_eq!(xy, base);
            } else {
                assert_eq!(xy, [local, 0.]);
                if local == 0. && step >= 0.033 {
                    assert!(base[0].abs() > 0.1, "control must reproduce the residual");
                }
            }
        }
        rb.Unmap(0, None);
    }
}
