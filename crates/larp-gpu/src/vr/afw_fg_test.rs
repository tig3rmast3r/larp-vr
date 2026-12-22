use super::*;
use crate::host::transition;
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};

#[test]
#[ignore = "run alone with PDAFWPlugin.dll beside the test binary and LARP_DLSS_PATH set"]
fn combined_gpu_readback() {
    let dev = &crate::host::offline_host().unwrap().device;
    println!("{}", crate::dlss::prepare().unwrap());
    let full = std::env::var_os("LARP_TEST_FULL_SIZE").is_some();
    let far = std::env::var_os("LARP_TEST_FAR").is_some();
    let restaurant = std::env::var_os("LARP_TEST_RESTAURANT").is_some();
    let disparity = if restaurant { 16 } else if far { 1 } else { 8 };
    let (w, h) = if far {
        (2688, 2496)
    } else if full {
        (3072u32, 2848u32)
    } else {
        (1920, 1080)
    };
    let bypass = std::env::var_os("LARP_TEST_AFW_NEAR").is_some();
    if bypass { set_afw_near(3); }
    let hybrid = std::env::var_os("LARP_TEST_HYBRID").is_some();
    let only = std::env::var_os("LARP_TEST_HYBRID_ONLY").is_some();
    let mut hybrid_state = None;
    let mut post = crate::dlssfg::afw::Interpolator::default();
    let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
    let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let copy = D3D12_RESOURCE_STATE_COPY_SOURCE;
    let tex = |format| {
        stereo::create_default_resource(
            dev,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: w as u64,
                Height: h,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            },
            rt,
        )
        .unwrap()
    };
    let color = tex(DXGI_FORMAT_R10G10B10A2_UNORM);
    let prior = tex(DXGI_FORMAT_R10G10B10A2_UNORM);
    let depth = Arc::new(tex(DXGI_FORMAT_R32_FLOAT));
    let mv = Arc::new(tex(DXGI_FORMAT_R16G16_FLOAT));
    unsafe {
        let queue: ID3D12CommandQueue = dev
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())
            .unwrap();
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let heap: ID3D12DescriptorHeap = dev
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 4,
                ..Default::default()
            })
            .unwrap();
        let mut rtvs = [heap.GetCPUDescriptorHandleForHeapStart(); 4];
        for (i, t) in [&color, &*depth, &*mv, &prior].into_iter().enumerate() {
            rtvs[i].ptr +=
                i * dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            dev.CreateRenderTargetView(t, None, rtvs[i]);
        }
        let mut pairs = 0;
        let (warp_alloc, warp_list) = ahead::command_pair(dev).unwrap();
        for seq in 1..=8 {
            let alloc: ID3D12CommandAllocator = dev
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = dev
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .unwrap();
            if seq == 1 {
                list.ClearRenderTargetView(rtvs[3], &[0., 1., 0., 1.], None);
                list.ResourceBarrier(&[transition(&prior, rt, read)]);
            }
            let views = if seq % 2 == 0 {
                [&color, &prior]
            } else {
                [&prior, &color]
            };
            let eye = seq as u32 % 2;
            let sign = if eye == 0 { 1 } else { -1 };
            let indoor = hybrid && (restaurant || std::env::var_os("LARP_TEST_INDOOR").is_some());
            if indoor {
                // Stationary vertical trim. Both real eyes agree, but the
                // depth estimate overstates disparity by four pixels or twelve up close.
                list.ResourceBarrier(&[transition(&prior, read, rt)]);
                list.ClearRenderTargetView(rtvs[3], &[0.05, 0., 0., 1.], None);
                list.ClearRenderTargetView(
                    rtvs[3],
                    &[0.9, 0., 0., 1.],
                    Some(&[windows::Win32::Foundation::RECT {
                        left: w as i32 / 2 - sign * disparity,
                        right: w as i32,
                        top: 0,
                        bottom: h as i32,
                    }]),
                );
                list.ResourceBarrier(&[transition(&prior, rt, read)]);
            }
            let step = if indoor || std::env::var_os("LARP_TEST_STILL").is_some() {
                0
            } else {
                12
            };
            let shift = (seq as i32 - 1) * step;
            let edge = w as i32 / 2 + sign * disparity + shift;
            list.ClearRenderTargetView(rtvs[0], &[0.05, 0., 0., 1.], None);
            list.ClearRenderTargetView(
                rtvs[0],
                &[0.9, 0., 0., 1.],
                Some(&[windows::Win32::Foundation::RECT {
                    left: edge,
                    right: w as i32,
                    top: 0,
                    bottom: h as i32,
                }]),
            );
            let active = [windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: (w / 2) as i32,
                bottom: (h / 2) as i32,
            }];
            if hybrid {
                list.ClearRenderTargetView(rtvs[1], &[0.; 4], None);
            }
            list.ClearRenderTargetView(
                rtvs[1],
                &[if restaurant { 0.1375 } else if indoor { 0.0625 } else if far { 0.00625 } else { 0.05 }, 0., 0., 0.],
                hybrid.then_some(&active[..]),
            );
            if bypass {
                // The top quarter sits at 50 cm. The existing moving edge
                // at the center stays at 2 m and must still be reconstructed.
                list.ClearRenderTargetView(rtvs[1], &[0.2, 0., 0., 0.],
                    Some(&[windows::Win32::Foundation::RECT {
                        left: 0, top: 0, right: w as i32, bottom: h as i32 / 4,
                    }]));
            }
            // A curved, near foreground over a bright green previous eye.
            // Alternating shallow depth ramps expose pinholes in point splats.
            let mesh = only && std::env::var_os("LARP_TEST_MESH").is_some();
            if mesh {
                for x in 0..96 {
                    let phase = (x % 32 - 16i32).abs() as f32;
                    let column = [windows::Win32::Foundation::RECT {
                        left: w as i32 / 8 + x,
                        right: w as i32 / 8 + x + 1,
                        top: 0,
                        bottom: h as i32 / 2,
                    }];
                    list.ClearRenderTargetView(
                        rtvs[1],
                        &[0.12 + phase * 0.002, 0., 0., 0.],
                        Some(&column),
                    );
                }
            }
            list.ClearRenderTargetView(
                rtvs[2],
                &[
                    (-2. * disparity as f32 * sign as f32 - step as f32) * if restaurant { 0.5 } else { 1. },
                    0.,
                    0.,
                    0.,
                ],
                None,
            );
            list.ResourceBarrier(&[
                transition(&color, rt, read),
                transition(&depth, rt, read),
                transition(&mv, rt, read),
            ]);
            let d = DepthSnapshot {
                reset: false,
                depth: Some(depth.clone()),
                motion: if hybrid && !restaurant { None } else { Some(mv.clone()) },
                motion_stamp: None,
                motion_scale: [1.; 2],
                jitter: [0.; 2],
                vectors_jittered: false,
                render: if hybrid { [w / 2, h / 2] } else { [w, h] },
                near: 0.1,
                far: 1000.,
                fov_rad: 2.0 * (h as f32 * 0.06 / 64.0).atan(),
                depth_inverted: true,
                game_pitch_rad: None,
                cam_mtx: Some([
                    [1., 0., 0., 0.],
                    [0., 1., 0., 0.],
                    [0., 0., 1., 0.],
                    [-0.03 * sign as f32, 0., 0., 1.],
                ]),
                seq,
            };
            let c = StereoConstants {
                src_w: w,
                src_h: h,
                asw_stale_eye: 1 - eye,
                afw_baseline: 0.06,
                ..Default::default()
            };
            let d = if std::env::var_os("LARP_TEST_SUBMISSION").is_some() {
                assert!(super::active());
                set_stereo_mode(AFW_FG_STEREO);
                crate::dlssfg::simulate_vr_submission(d.clone());
                let actual = latest_depth().unwrap();
                assert_eq!(actual.seq, seq);
                assert!(Arc::ptr_eq(actual.depth.as_ref().unwrap(), &depth));
                assert!(Arc::ptr_eq(actual.motion.as_ref().unwrap(), &mv));
                actual
            } else { d };
            assert!(afw_pair(
                &DepthSnapshot {
                    seq: d.seq - 1,
                    ..d.clone()
                },
                &d,
                hybrid
            ));
            let fresh_only = only && std::env::var_os("LARP_TEST_RECOVERY").is_some();
            let mut old = d.clone();
            if !fresh_only {
                old.seq -= 1;
                old.cam_mtx.as_mut().unwrap()[3][0] *= -1.;
            }
            let views = if fresh_only { [&color, &color] } else { views };
            let mut mask_readback = None;
            let frames = if hybrid {
                let (other, frames) = stereo::hybrid::Hybrid::record(
                    &mut hybrid_state,
                    dev,
                    &list,
                    views,
                    &old,
                    &d,
                    &c,
                    (!only).then_some(&mut post),
                )
                .unwrap();
                let (_, repeat) = stereo::hybrid::Hybrid::record(
                    &mut hybrid_state,
                    dev,
                    &list,
                    views,
                    &old,
                    &d,
                    &c,
                    (!only).then_some(&mut post),
                )
                .unwrap();
                assert!(repeat.is_none());
                if std::env::var_os("LARP_TEST_HYBRID_ONLY").is_some() {
                    Some(if eye == 0 {
                        [color.clone(), other]
                    } else {
                        [other, color.clone()]
                    })
                } else {
                    frames
                }
            } else if std::env::var_os("LARP_TEST_AHEAD").is_some() {
                let eyes = std::array::from_fn(|i| {
                    let fresh = i == eye as usize;
                    SharedFrame {
                        color: views[i].clone(), ui: None, format: DXGI_FORMAT_R10G10B10A2_UNORM,
                        width: w, height: h, depth: Some(if fresh { d.clone() } else { old.clone() }),
                        live_fov_rad: Some(d.fov_rad), stamped_q: None, is_gen: false, alternate_input: None,
                        fence_val: seq + u64::from(fresh), pose_ms: seq * 28, slot: i,
                    }
                });
                let ready = ahead::record(dev, &queue, &list, &mut post, &eyes, 0.06).unwrap();
                let ids = eyes.each_ref().map(|f| f.fence_val);
                assert!(ready.matches(Some(ids), &c));
                assert!(!ready.matches(Some([ids[1],ids[0]]), &c));
                assert!(!ready.matches(None, &c));
                // Record display against the pending GPU output on the same queue.
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                warp_alloc.Reset().unwrap();
                warp_list.Reset(&warp_alloc,None).unwrap();
                assert!(pd::interpolate(&mut post, &warp_list, &d, &c).is_none());
                ready.generated
            } else {
                let other = pd::record(dev, &queue, &list, &color, &d, &c, &prior, &old).expect("PureDark pair");
                if bypass {
                    let all = D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE;
                    list.ResourceBarrier(&[transition(&other, all, copy)]);
                    mask_readback = Some(crate::capture::read_back(dev, &list, &other).unwrap());
                    list.ResourceBarrier(&[transition(&other, copy, all)]);
                }
                let frames = pd::interpolate(&mut post, &list, &d, &c);
                assert!(
                    pd::interpolate(&mut post, &list, &d, &c).is_none(),
                    "repeated frame"
                );
                frames
            };
            let list = if std::env::var_os("LARP_TEST_AHEAD").is_some() { warp_list.clone() } else { list };
            let buffers = frames.as_ref().map(|eyes| {
                eyes.each_ref().map(|t| {
                    list.ResourceBarrier(&[transition(t, read, copy)]);
                    let b = crate::capture::read_back(dev, &list, t).unwrap();
                    list.ResourceBarrier(&[transition(t, copy, read)]);
                    b
                })
            });
            list.ResourceBarrier(&[
                transition(&color, read, rt),
                transition(&depth, read, rt),
                transition(&mv, read, rt),
            ]);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            queue.Signal(&fence, seq).unwrap();
            fence.SetEventOnCompletion(seq, Default::default()).unwrap();
            dev.GetDeviceRemovedReason().unwrap();
            if let Some((buf, fp)) = mask_readback {
                let mut ptr = std::ptr::null_mut();
                buf.Map(0, None, Some(&mut ptr)).unwrap();
                let green = |y: u32| {
                    let offset = fp.Offset as usize + (fp.Footprint.RowPitch * y + w * 2) as usize;
                    (ptr.cast::<u8>().add(offset).cast::<u32>().read() >> 10) & 1023
                };
                assert!(green(h/8) > 1000, "near pixels must use the real prior eye");
                assert!(green(h/2) < 10, "far pixels must still use AFW");
                buf.Unmap(0, None);
            }
            if let Some(buffers) = buffers {
                pairs += 1;
                for (i, (buf, fp)) in buffers.into_iter().enumerate() {
                    let mut ptr = std::ptr::null_mut();
                    buf.Map(0, None, Some(&mut ptr)).unwrap();
                    let row = std::slice::from_raw_parts(
                        ptr.cast::<u8>()
                            .add(
                                fp.Offset as usize
                                    + fp.Footprint.RowPitch as usize * (h / 2) as usize,
                            )
                            .cast::<u32>(),
                        w as usize,
                    );
                    if only && !indoor && i != eye as usize {
                        if mesh {
                            let start = w as usize / 4 + if eye == 0 { 12 } else { 102 };
                            let leaks = row[start..start + 120]
                                .iter()
                                .filter(|&&p| (p >> 10) & 1023 > 512)
                                .count();
                            assert_eq!(leaks, 0, "older eye leaked through a continuous surface");
                        }
                        let hole = if eye == 0 { w as usize - 1 } else { 0 };
                        if fresh_only {
                            assert_eq!(row[hole], if hole == 0 { row[1] } else { row[hole - 1] });
                            assert!(!row.iter().any(|p| (p >> 10) & 1023 > 1000 && p & 1023 < 10));
                        }
                        assert!(
                            fresh_only || (row[hole] >> 10) & 1023 > 1000,
                            "old eye must fill uncovered pixels"
                        );
                        assert!(
                            (row[w as usize / 4] >> 10) & 1023 < 50,
                            "fresh eye must replace covered pixels"
                        );
                    }
                    let pos = row
                        .iter()
                        .position(|v| v & 1023 > 470)
                        .unwrap_or(w as usize);
                    buf.Unmap(0, None);
                    println!("frame {seq} eye {i}: edge {pos}");
                    let expected = w as i32 / 2 + [disparity, -disparity][i] + shift
                        - if std::env::var_os("LARP_TEST_HYBRID_ONLY").is_some() {
                            0
                        } else {
                            step / 2
                        };
                    assert!(
                        pos.abs_diff(expected as usize) <= 2,
                        "expected edge at {expected}, got {pos} in eye {i} on frame {seq}"
                    );
                }
            }
        }
        assert!(pairs >= 4, "generated {pairs} stereo pairs");
    }
}
