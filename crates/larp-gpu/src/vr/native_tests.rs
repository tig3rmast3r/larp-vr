//! Hardware checks for complete native stereo pairs, independent of OSR.
use super::osr_fg::{retire_test_pair, test_queue, test_texture};
use crate::host;
use windows::Win32::Graphics::Dxgi::Common::*;

#[test]
#[ignore = "isolated D3D12 hardware queue test"]
fn dual_pass_queue_gpu() {
    let _device = test_queue();
    host::verify_dual_queues();
}

#[test]
#[ignore = "requires test ofxr_ofa.dll and NVIDIA hardware"]
fn native_hybrid_gpu() {
    use super::{
        XrQuaternionf,
        framegen::alternate::{
            Input,
            native::{Native, Stamp, select},
        },
    };
    use windows::core::Interface;
    let (device, queue, fence) = test_queue();
    let src: [_; 4] =
        std::array::from_fn(|_| test_texture(device, DXGI_FORMAT_R8G8B8A8_UNORM, 1280, 720));
    let mv = std::sync::Arc::new(test_texture(device, DXGI_FORMAT_R16G16_FLOAT, 640, 360));
    let depth = std::sync::Arc::new(test_texture(device, DXGI_FORMAT_R32_FLOAT, 640, 360));
    let pose = |n: f32| {
        let (y, w) = (n * 0.001).sin_cos();
        XrQuaternionf {
            y,
            w,
            ..XrQuaternionf::IDENTITY
        }
    };
    for swap in [false, true] {
        let mut eyes: [std::collections::VecDeque<_>; 2] = Default::default();
        for serial in 0..4u64 {
            let eye = serial as usize % 2;
            let pair = serial / 2 + 1;
            eyes[eye ^ usize::from(swap)].push_back(super::SharedFrame {
                color: src[serial as usize].clone(),
                ui: None,
                format: DXGI_FORMAT_R8G8B8A8_UNORM,
                width: 1280,
                height: 720,
                depth: None,
                live_fov_rad: Some(1.2),
                stamped_q: Some((3, pose(pair as f32))),
                is_gen: false,
                fence_val: serial + 1,
                pose_ms: serial * 13,
                slot: serial as usize,
                native_stamp: Some(Stamp {
                    pair,
                    eye,
                    space: 3,
                }),
                alternate_input: Some(super::alternate_input::Pass {
                    serial,
                    swap,
                    reset: false,
                }),
            });
        }
        assert!(select(&eyes, 1, swap, None, 3).is_none());
        for (done, drain, expected) in [(2, None, 1), (3, None, 1), (4, Some(1), 1), (4, None, 2)] {
            let (p, pass) = select(&eyes, done, swap, drain, 3).unwrap();
            assert_eq!(pass.serial, expected);
            let route = swap;
            assert_eq!(pass.swap, route);
            for i in 0..2 {
                assert_eq!(
                    p[i].color.as_raw(),
                    src[(expected as usize - 1) * 2 + (i ^ usize::from(route))].as_raw()
                );
            }
        }
        eyes[usize::from(swap)].pop_back();
        assert_eq!(select(&eyes, 4, swap, None, 3).unwrap().1.serial, 1);
        eyes[usize::from(!swap)].pop_front();
        assert!(select(&eyes, 4, swap, None, 3).is_none());
    }
    let mut tick = 0;
    for quality in [25, 50] {
        for rate in 1..=4 {
            let mut fg = Native::new((rate, quality));
            let mut ok = 0;
            if rate >= 3 {
                let phased = super::framegen::test_phased_available();
                eprintln!("Native {rate}x phased provider={phased}");
            }
            for n in 1..=120u64 {
                let serial = n + if ok == 1 { 3 } else { 0 };
                let offset = (serial % 2) as usize * 2;
                let input = Input {
                    serial,
                    fresh: 0,
                    fov: 1.2,
                    baseline: 0.065,
                    space: 1,
                    reset: false,
                    catch_up: false,
                    poses: [pose(serial as f32); 2],
                };
                let guides = std::array::from_fn(|i| {
                    Some(super::DepthSnapshot {
                        motion_stamp: Some(super::MotionStamp {
                            recording: serial * 2 + i as u64,
                            middle: Some((i ^ 1) as u8),
                        }),
                        reset: false,
                        depth: Some(depth.clone()),
                        motion: Some(mv.clone()),
                        motion_scale: [640., 360.],
                        jitter: [0.25, -0.25],
                        vectors_jittered: false,
                        render: [640, 360],
                        near: f32::from_bits((0.05f32.to_bits() & !127) | i as u32),
                        far: 10000.,
                        fov_rad: 1.2,
                        depth_inverted: true,
                        game_pitch_rad: None,
                        cam_mtx: None,
                        seq: serial * 2 + i as u64,
                    })
                });
                let mut phases = 0;
                for step in 1..=rate + 1 {
                    // After a cut, exercise 1/4 -> 3/4 -> repeated 3/4.
                    let skip = ok == 1 && rate == 4 && step == 2;
                    let k = if skip { 3 } else { step };
                    let colors = [&src[offset], &src[offset + 1]];
                    let result = fg.display(
                        device,
                        &queue,
                        None,
                        input,
                        colors,
                        &guides,
                        (
                            i64::from(k) * 10_000_000,
                            10_000_000,
                            serial * 10 * rate as u64,
                        ),
                    );
                    tick += 1;
                    retire_test_pair(device, &queue, &fence, tick);
                    if let Some((out, t)) = result {
                        phases += 1;
                        assert!(k < rate && step == phases);
                        assert_eq!(t, k as f32 / rate as f32);
                        assert_ne!(out.images[0].as_raw(), out.images[1].as_raw());
                        for i in 0..2 {
                            let q = pose(serial as f32 - 1. + t);
                            assert!((out.poses[i].y - q.y).abs() < 0.00001);
                            assert!(src.iter().all(|s| s.as_raw() != out.images[i].as_raw()));
                        }
                    }
                }
                if rate == 1 {
                    assert_eq!(phases, 0);
                    ok = 2;
                    break;
                }
                if phases != 0 {
                    assert_eq!(phases, rate - 1);
                    assert_eq!(fg.phased(), rate >= 3 && super::framegen::test_phased_available());
                    assert_eq!(super::framegen::native_test_status(), 1);
                    ok += 1;
                    if ok == 2 {
                        break;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
            assert_eq!(ok, 2, "{quality}% {rate}x failed");
            println!(
                "Native {quality}% {rate}x both eyes, timestamps, phases, real endpoint verified"
            );
        }
    }
}
