//! Post-reconstruction DLSS-G. Owned by the single OpenXR worker, independent
//! of the title's pre-AFW generator and its pacer. All inputs are HUD-less.
use super::*;

static STATE: AtomicU32 = AtomicU32::new(0);
/// In-between pairs generated to each real pair now (1 = 2x, 2 = 3x).
static EACH: AtomicU32 = AtomicU32::new(1);
pub(crate) fn status() -> &'static str {
    if crate::vr::hybrid_selected() {
        return match STATE.load(Relaxed) {
            1 if EACH.load(Relaxed) >= 2 => "DLSS FG 3x after Hybrid",
            1=>"DLSS FG 2x after Hybrid",
            2=>"DLSS FG unavailable (Hybrid only)",
            _=>"DLSS FG waiting for Hybrid",
        };
    }
    if crate::vr::osr_selected() && crate::vr::stereo_mode() == 5 {
        return match STATE.load(Relaxed) {
            1 if EACH.load(Relaxed) >= 2 => "DLSS FG 3x after OSR",
            1 => "DLSS FG 2x after OSR",
            2 => "DLSS FG unavailable (OSR only)",
            _ => "DLSS FG waiting for OSR",
        };
    }
    match STATE.load(Relaxed) {
        1 if EACH.load(Relaxed) >= 2 => "DLSS FG 3x after AFW",
        1 => "DLSS FG 2x after AFW",
        2 => "DLSS FG unavailable (AFW only)",
        _ => "DLSS FG waiting for AFW",
    }
}

// Latch only after successful generation. A brief input gap must not change
// the producer's rate. Unlock on sustained loss, shutdown or NGX failure.
static LAST_GENERATED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn recent(now: u64, last: u64) -> bool {
    last != 0 && now.saturating_sub(last) < 250
}

pub(crate) fn running() -> bool {
    let state = STATE.load(Relaxed);
    if crate::vr::hybrid_selected() { return state == 1; }
    state != 2 && recent(crate::vr::elapsed_ms(), LAST_GENERATED.load(Relaxed))
}

/// In-between pairs wanted per real pair: two (3x) for AFW, OSR and Hybrid under the
/// 1/3 FPS lock, so a real pair and its generated ones fill exactly three refreshes at any rate
/// (24 fps @ 72 Hz, 30 @ 90, 40 @ 120); one (2x) otherwise.
pub(crate) fn wanted_each() -> u32 {
    if crate::vr::afw_fg_selected() && crate::vr::fps_lock_mode() == 2 { 2 } else { 1 }
}

pub(crate) struct Pair<'a> {
    pub color: [&'a ID3D12Resource; 2],
    pub depth: [&'a ID3D12Resource; 2],
    pub motion: &'a ID3D12Resource,
    pub camera: Camera,
    pub current: usize,
    pub baseline: f32,
    pub seq: u64,
    /// `motion` holds camera-reprojected vectors in output pixels (Kestrel Hybrid option);
    /// otherwise it is zero and DLSS-G interpolates on optical flow alone.
    pub vectors: bool,
}

#[derive(Default)]
pub(crate) struct Interpolator {
    pub(crate) osr_guides: Option<Result<crate::vr::osr_fg::Guides, String>>,
    features: [Option<NgxDlssFeature>; 2],
    /// `output[k][eye]`: the k-th in-between picture of the current real pair.
    output: [[Option<ID3D12Resource>; 2]; 2],
    last: Option<(u64, usize, f32, [View; 2], Instant, u32)>,
    failed: bool,
    resets: [u32; 6],
    /// Most in-between pictures NGX makes per real frame (DLSSG.MultiFrameCountMax).
    most: u32,
    /// In-between pairs made for the current real pair, and how many were handed out.
    each: u32,
    served: u32,
}

impl Drop for Interpolator {
    fn drop(&mut self) {
        LAST_GENERATED.store(0, Relaxed);
        STATE.store(0, Relaxed);
    }
}

impl Interpolator {
    pub fn take_resets(&mut self) -> [u32;6] {
        std::mem::take(&mut self.resets)
    }

    pub fn has_resources(&self) -> bool {
        self.failed || self.features[0].is_some() || self.osr_guides.is_some()
    }

    // On repeated refreshes serve the next 3x output without re-recording guides.
    pub(crate) fn osr_refresh(&mut self, seq: u64) -> Option<Option<[ID3D12Resource; 2]>> {
        if self.failed {
            return Some(None);
        }
        self.last.as_ref().is_some_and(|v| v.0 == seq).then(|| self.take_next())
    }

    pub(crate) fn osr_unavailable(&mut self, reason: &str) {
        let report = STATE.load(Relaxed) != 2;
        self.interrupt();
        STATE.store(2, Relaxed);
        if report {
            crate::vr::vr_log(&format!("vr: DLSS FG unavailable after OSR ({reason}), displaying OSR pairs"));
        }
    }
    // No evaluation on a missing guide. The next call still validates sequence,
    // alternating eye, spacing, FOV and time before using either eye's history.
    pub fn guide_gap(&mut self) {
        if self.last.as_ref().is_some_and(|v| v.4.elapsed() >= Duration::from_millis(100)) {
            self.interrupt();
        }
    }

    /// Where the last handed-out in-between pair sits between the two real pairs (0..1).
    pub fn fraction(&self) -> f32 {
        self.served as f32 / (self.each + 1) as f32
    }

    fn take_next(&mut self) -> Option<[ID3D12Resource; 2]> {
        if self.served >= self.each {
            return None;
        }
        let k = self.served as usize;
        self.served += 1;
        Some(self.output[k].each_ref().map(|o| o.as_ref().unwrap().clone()))
    }

    pub fn interrupt(&mut self) {
        self.last = None;
        self.each = 0;
        self.served = 0;
        if !self.failed {
            STATE.store(0, Relaxed);
        }
    }

    // Called after the prior VR fence. Keep both feature handles and output
    // textures alive even on a partial failure until this list has retired.
    pub fn record(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        pair: Pair<'_>,
    ) -> Option<[ID3D12Resource; 2]> {
        if self.failed {
            return None;
        }
        // Same real pair on a later refresh: its next in-between pair (3x), else the real one.
        if self.last.as_ref().is_some_and(|v| v.0 == pair.seq) {
            return self.take_next();
        }
        match self.generate(list, pair) {
            Ok(result) => {
                if result.is_some() {
                    LAST_GENERATED.store(crate::vr::elapsed_ms(), Relaxed);
                }
                if result.is_some() && STATE.swap(1, Relaxed) != 1 {
                    crate::vr::vr_log(&format!(
                        "vr: post-{} DLSS FG {}x active (NGX max {} generated){}",
                        if crate::vr::hybrid_selected() { "Hybrid" } else if crate::vr::osr_selected() { "OSR" } else { "AFW" },
                        self.each + 1,
                        self.most,
                        if crate::vr::hybrid_selected() { "" } else { " (independent left/right optical flow)" },
                    ));
                }
                result
            }
            Err(reason) => {
                self.failed = true;
                STATE.store(2, Relaxed);
                crate::vr::vr_log(&format!(
                    "vr: post-reconstruction DLSS FG unavailable: {reason}. Using real stereo pairs."
                ));
                None
            }
        }
    }

    fn generate(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        pair: Pair<'_>,
    ) -> Result<Option<[ID3D12Resource; 2]>, String> {
        let desc = unsafe { pair.color[0].GetDesc() };
        let size = [desc.Width as u32, desc.Height];
        let made = Made {
            picture: (size[0], size[1], desc.Format.0),
            render: size,
            flags: 0,
        };
        let mut inputs = Inputs {
            serial: 0,
            nr_epoch: 0,
            copies: Arc::new(InputCopies {
                depth: pair.depth[0].clone(),
                vectors: pair.motion.clone(),
                made_for: unsafe { [pair.depth[0].GetDesc(), pair.motion.GetDesc()] },
            }),
            render: size,
            vectors_size: size,
            vectors_scale: if pair.vectors { [1.0; 2] } else { [0.0; 2] },
            jitter: [0.0; 2],
            reset: false,
            planes: [pair.camera.near, pair.camera.far],
            fov: pair.camera.fov_degrees.to_radians(),
            depth_inverted: true,
            vectors_jittered: false,
            vectors_at_output: true,
            per_eye_vectors: false,
            camera: None,
            consumed: Default::default(),
        };
        let Some(view) = View::of(&pair.camera, &inputs) else {
            self.interrupt();
            return Ok(None);
        };
        let mut views = [view; 2];
        let mut other = pair.camera;
        // Match the signed translation used by the PureDark bridge.
        let offset = if pair.current == 0 {
            pair.baseline
        } else {
            -pair.baseline
        };
        for i in 0..3 {
            other.matrix[3][i] += other.matrix[0][i] * offset;
        }
        views[1 - pair.current] = View::of(&other, &inputs).ok_or("invalid eye pose")?;
        if self.most == 0 {
            // Probe once; any failure keeps plain 2x.
            self.most = ngx_most_generated().unwrap_or(1).max(1);
        }
        let n = wanted_each().min(self.most).max(1);
        EACH.store(n, Relaxed);
        let reason = match &self.last {
            None => Some(0),
            // A 2x <-> 3x switch restarts the history like a new sequence.
            Some((.., count)) if *count != n => Some(1),
            Some((seq, ..)) if seq.checked_add(1) != Some(pair.seq) => Some(1),
            Some((_, eye, ..)) if *eye == pair.current => Some(2),
            Some((_, _, base, ..)) if !((base - pair.baseline).abs() < 0.0001) => Some(3),
            Some((_, _, _, prev, ..)) if !((prev[0].fov - view.fov).abs() < 0.01) => Some(4),
            Some((.., when, _)) if when.elapsed() >= Duration::from_millis(100) => Some(5),
            _ => None,
        };
        let previous = if let Some(i) = reason {
            self.resets[i] += 1;
            None
        } else { self.last };
        for i in 0..2 {
            if self.features[i]
                .as_ref()
                .is_some_and(|f| f.made_for != made)
            {
                return Err("resolution changed, restart required".into());
            }
            for k in 0..n as usize {
                if self.output[k][i].is_none() {
                    let mut out = desc;
                    out.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
                    self.output[k][i] = Some(texture(&out, INPUT_REST).ok_or("output allocation failed")?);
                }
            }
            for k in n as usize..self.output.len() {
                self.output[k][i] = None;
            }
            if self.features[i].is_none() {
                self.features[i] = Some(
                    make_ngx_dlss_feature(list, made)
                        .ok_or_else(|| format!("NGX creation failed for eye {i}"))?,
                );
            }
        }
        if self.features[0].as_ref().unwrap().handle == self.features[1].as_ref().unwrap().handle {
            return Err("NGX shared the two eye histories".into());
        }
        for i in 0..2 {
            Arc::get_mut(&mut inputs.copies).unwrap().depth = pair.depth[i].clone();
            let outs: Vec<ID3D12Resource> =
                (0..n as usize).map(|k| self.output[k][i].as_ref().unwrap().clone()).collect();
            let pictures = Pictures {
                kept: pair.color[i].clone(),
                generated: outs.clone(),
                over: Vec::new(),
                over_for: Vec::new(),
                made_for: made.picture,
            };
            let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
            let to_write: Vec<_> = outs.iter().map(|o| transition(o, INPUT_REST, write)).collect();
            unsafe { list.ResourceBarrier(&to_write) };
            // MultiFrameIndex k of n: the k/(n+1) point between the previous real frame and this one.
            let mut res = Ok(());
            for k in 1..=n {
                res = evaluate_ngx_dlss(
                    list,
                    self.features[i].as_ref().unwrap(),
                    &pictures,
                    &inputs,
                    &views[i],
                    previous.as_ref().map(|p| &p.3[i]),
                    n,
                    k,
                    previous.is_none(),
                    !pair.vectors,
                    false,
                );
                if res.is_err() {
                    break;
                }
            }
            let to_rest: Vec<_> = outs.iter().map(|o| transition(o, write, INPUT_REST)).collect();
            unsafe { list.ResourceBarrier(&to_rest) };
            res?;
        }
        self.last = Some((pair.seq, pair.current, pair.baseline, views, Instant::now(), n));
        // Reset primes history. The next consecutive frame yields `n` in-between pairs: the
        // first now, the others on the following refreshes (`take_next`), then the real pair.
        self.served = 0;
        self.each = if previous.is_some() { n } else { 0 };
        Ok(self.take_next())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};

    #[test]
    fn automatic_lock_survives_transient_input_loss_only() {
        assert!(!recent(20, 0));
        for delay in [0, 14, 28, 56, 100, 249] {
            assert!(recent(500 + delay, 500));
        }
        assert!(!recent(750, 500));
    }

    #[test]
    #[ignore = "requires NVIDIA DLSS-G and LARP_DLSS_PATH; run in isolation"]
    fn post_afw_gpu() {
        // The isolated test exe lacks the game's Agility SDK data exports.
        // Use the same staged SDK as the OSR probe when present.
        if std::env::current_exe().unwrap().with_file_name("D3D12").join("D3D12Core.dll").is_file() {
            unsafe {
                let mut sdk: Option<ID3D12SDKConfiguration> = None;
                D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut sdk).unwrap();
                // Non-developer Windows installations can reject process SDK overrides.
                // Let offline_host validate the system runtime in that case.
                if let Err(e) = sdk.unwrap().SetSDKVersion(620, windows::core::s!(".\\D3D12\\")) {
                    eprintln!("Agility override unavailable, testing the system D3D12 runtime: {e}");
                }
            }
        }
        let device = &crate::host::offline_host().unwrap().device;
        println!("{}", crate::dlss::prepare().unwrap());
        let tex = |format| {
            texture(
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: 1920,
                    Height: 1080,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    ..Default::default()
                },
                INPUT_REST,
            )
            .unwrap()
        };
        let colors = [
            tex(DXGI_FORMAT_R8G8B8A8_UNORM),
            tex(DXGI_FORMAT_R8G8B8A8_UNORM),
        ];
        let depths = [tex(DXGI_FORMAT_R32_FLOAT), tex(DXGI_FORMAT_R32_FLOAT)];
        let mv = tex(DXGI_FORMAT_R16G16_FLOAT);
        let mut state = Interpolator::default();
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())
                .unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let mut filter = crate::vr::cadence::EyeSpacing::default();
            let mut stable = 0;
            for seq in (1..=12).chain([14, 15]) {
                if seq == 8 || seq == 14 {
                    // A missed display tick preserves the next consecutive
                    // pair, but skipping an actual input still forces a reset.
                    state.guide_gap();
                    assert!(running());
                }
                let mm = if seq%2==0 {59.3} else {59.5};
                if let Some(value) = filter.observe(mm) { stable = value; }
                // First 4 frames reproduce raw IPD jitter, then hold a filtered baseline.
                let baseline = if seq<=4 {mm * 0.001} else {stable as f32 * 0.0001};
                let a: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .unwrap();
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None)
                    .unwrap();
                let result = state.record(
                    &list,
                    Pair {
                        color: colors.each_ref(),
                        depth: depths.each_ref(),
                        motion: &mv,
                        camera: Camera {
                            matrix: [
                                [1., 0., 0., 0.],
                                [0., 1., 0., 0.],
                                [0., 0., 1., 0.],
                                [0., 0., 0., 1.],
                            ],
                            near: 0.1,
                            far: 1000.,
                            fov_degrees: 90.,
                            aspect: 1920. / 1080.,
                        },
                        current: seq as usize % 2,
                        baseline,
                        seq,
                        vectors: false,
                    },
                );
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                queue.Signal(&fence, seq).unwrap();
                fence.SetEventOnCompletion(seq, Default::default()).unwrap();
                device.GetDeviceRemovedReason().unwrap();
                assert_eq!(result.is_some(), seq > 5 && seq != 14);
            }
            assert_eq!(state.take_resets(),[1,1,0,4,0,0]);
        }
    }
}
