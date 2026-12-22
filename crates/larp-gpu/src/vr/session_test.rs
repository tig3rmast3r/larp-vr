use super::*;
use std::time::Instant;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;

/// Shows blank frames through the real worker thread, without the title. Works with Monado's
/// simulated headset (`SIMULATED_ENABLE=1 monado-service`).
#[test]
#[ignore = "run alone with LARP_VR=1 and a connected headset; LARP_TEST_SECONDS for longer than 5 s"]
fn frames_reach_the_headset() {
    let seconds = std::env::var("LARP_TEST_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    assert!(active(), "set LARP_VR=1");
    proton::prepare();
    let host = crate::host::offline_host().unwrap();
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let shown = create_copy_texture(&host.device, 1920, 1080, format).unwrap();
    let start = Instant::now();
    let mut second = 0;
    while start.elapsed() < Duration::from_secs(seconds) {
        submit_frame(
            host,
            &shown,
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            format,
            0,
        );
        std::thread::sleep(Duration::from_millis(16));
        unsafe { host.device.GetDeviceRemovedReason() }.expect("the device was lost");
        if start.elapsed().as_secs() != second {
            second = start.elapsed().as_secs();
            println!(
                "{second} s: {} frames, live={}",
                frames_submitted(),
                HEAD_LIVE.load(Ordering::Relaxed)
            );
        }
    }
    assert!(
        frames_submitted() > 0,
        "no frame was shown; see %LOCALAPPDATA%\\larp\\vr.log"
    );
}
