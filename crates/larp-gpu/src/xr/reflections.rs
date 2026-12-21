//! Same-eye histories for the two original indirect temporal reflection
//! resolves. At n the title supplies history n-1. Last frame's snapshot
//! therefore contains n-2. Only redirect this resolve's private list words.
mod constants;
mod probe;
mod reproject;
mod surfaces;

use super::gi::{
    self,
    camera::{Pairing, Sample},
};
use crate::descriptor::{View, host::HostHeap};
use crate::host::{self, HostList};
use crate::pipeline::host::HostPipeline;
use anyhow::{Context, Result, ensure};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;
use windows::Win32::Graphics::Direct3D12::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Opaque,
    Alpha,
}

impl Kind {
    pub(crate) fn of(hash: &str) -> Option<Self> {
        match hash {
            "71883e40620a567a" => Some(Self::Opaque),
            "34992f2b65a789a5" => Some(Self::Alpha),
            _ => None,
        }
    }

    fn history(self) -> &'static [usize] {
        match self {
            Self::Opaque => &[8, 9, 10, 5], // colour, signed depth, oct normal, statistics
            Self::Alpha => &[9, 3],         // colour, mask
        }
    }

    fn vp(self) -> usize {
        if self == Self::Opaque { 19 } else { 20 }
    }
}

struct Frame {
    sample: Sample,
    slot: Arc<surfaces::Slot>,
    compute: bool,
}

#[derive(Default)]
struct State {
    pairing: Pairing,
    render: [u32; 2],
    pso: Option<(ID3D12RootSignature, ID3D12PipelineState)>,
    disabled: bool,
    pool: surfaces::Pool,
    last: Option<Frame>,
    before: Option<Sample>,
    seen: u64,
    allowed: u64,
    calls: u64,
    remaps: [u64; 2],
    errors: u64,
}

impl State {
    fn reset(&mut self) {
        self.last = None;
        self.before = None;
    }
}

static LANES: LazyLock<[Mutex<State>; 2]> = LazyLock::new(Default::default);

pub(crate) fn counters(kind: Kind) -> Option<[u64; 5]> {
    let s = LANES[kind as usize].try_lock().ok()?;
    Some([s.seen, s.allowed, s.calls, s.remaps.iter().sum(), s.errors])
}

pub(crate) fn at_sr(tag: Option<(usize, u64)>, render: [u32; 2]) {
    let now = Instant::now();
    for lane in LANES.iter() {
        let mut s = super::lock(lane);
        if s.render != render || tag.is_none() {
            s.reset();
        }
        s.render = render;
        s.pairing.sr(tag, now);
    }
}

pub(crate) fn camera(kind: Kind) -> Option<Sample> {
    let camera = crate::dlssfg::current_camera();
    let tag = super::sr_eye(camera);
    let view = camera.as_ref().and_then(gi::camera::view);
    let mut s = super::lock(&LANES[kind as usize]);
    s.seen += 1;
    let active = s.pairing.gi(tag.filter(|_| view.is_some()), Instant::now()) && !s.disabled;
    s.allowed += u64::from(active);
    if s.seen <= 2 || s.seen.is_multiple_of(300) || (active && s.allowed == 1) {
        tracing::info!(?kind,?tag,render=?s.render,seen=s.seen,allowed=s.allowed,streak=s.pairing.streak(),active,"AER: RT camera");
    }
    if !active {
        s.reset();
        return None;
    }
    let (eye, serial) = tag?;
    Some(Sample {
        eye,
        serial,
        view: view?,
    })
}

pub(crate) fn failed(kind: Kind, eye: usize, error: anyhow::Error) {
    let mut s = super::lock(&LANES[kind as usize]);
    s.reset();
    s.errors += 1;
    if s.errors <= 4 || s.errors.is_multiple_of(300) {
        tracing::warn!(?kind, eye, ?error, errors = s.errors, "AER: RT fallback");
    }
}

const META_BYTES: u64 = 4096;
const TABLE_OFFSET: u64 = 1024;
const RAY_BYTES: u64 = 776;

// Match the translated CBV load, including the tagged 16-byte heap offset.
// Do not dereference this address through the title CPU mapping.
fn ray_binding(word: u32, null: u32) -> Option<(u32, u32)> {
    use larp_shader::emit::{CONSTANTS_IN_HEAP, heap_view_slot, view_heap_limit};
    if word == null {
        return None;
    }
    if word & CONSTANTS_IN_HEAP != 0 {
        Some((heap_view_slot(), word << 4))
    } else {
        (word < view_heap_limit()).then_some((word, 0))
    }
}

pub(crate) struct Inputs {
    history: [u32; 4],
    motion: u32,
    depth: u32,
    scale: [f32; 2],
    vp: Vec<u32>,
    ray_binding: Option<(u32, u32)>,
}

impl Inputs {
    pub(crate) fn read(
        kind: Kind,
        null: u32,
        word: impl Fn(usize, usize) -> Option<u32>,
        view: impl Fn(usize, usize) -> Option<View>,
    ) -> Result<Self> {
        let texture = |table, index| -> Result<u32> {
            let slot = word(table, index)
                .filter(|&v| v != null && v < larp_shader::emit::view_heap_limit());
            slot.with_context(|| format!("missing texture T{table}[{index}]"))
        };
        let mut history = [0; 4];
        for (i, &k) in kind.history().iter().enumerate() {
            history[i] = texture(1, k)?;
        }
        let motion = texture(0, 66)?;
        let depth = texture(0, 94)?;
        let scale = view(1, 1)
            .as_ref()
            .and_then(constants::scale)
            .context("invalid motion scale")?;
        let vp = view(1, kind.vp())
            .as_ref()
            .and_then(constants::read)
            .context("missing previous VP")?;
        let ray_binding = if kind == Kind::Opaque {
            Some(
                word(0, 129)
                    .and_then(|w| ray_binding(w, null))
                    .context("missing GPU ray binding T0[129]")?,
            )
        } else {
            None
        };
        Ok(Self {
            history,
            motion,
            depth,
            scale,
            vp,
            ray_binding,
        })
    }
}

struct Patch {
    history: [u32; 4],
    motion: u32,
    vp: u32,
    rays: Option<u32>,
}

impl Patch {
    fn apply(&self, kind: Kind, table: usize, words: &mut [u32]) {
        if table == 0 {
            words[66] = self.motion;
            if let Some(slot) = self.rays {
                words[129] = slot;
            }
        } else {
            for (&k, &slot) in kind.history().iter().zip(&self.history) {
                words[k] = slot;
            }
            words[kind.vp()] = self.vp;
        }
    }
}

/// Compact t252 lists in root order, not creation order. The two recognised
/// shaders use fixed indices only. Keep every entry through the highest read
/// including otherwise untouched UAVs and the alpha pass's original CBV.
pub(crate) struct Tables {
    original: Vec<u32>,
    split: usize,
}

impl Tables {
    pub(crate) fn read(kind: Kind, word: impl Fn(usize, usize) -> Option<u32>) -> Result<Self> {
        let split = 130;
        let counts = [split, kind.vp() + 1];
        let mut original = Vec::with_capacity(counts.iter().sum());
        for (t, count) in counts.into_iter().enumerate() {
            for k in 0..count {
                original.push(word(t, k).with_context(|| format!("truncated list T{t}[{k}]"))?);
            }
        }
        ensure!(
            TABLE_OFFSET + 4 * original.len() as u64 <= META_BYTES,
            "reflection lists too large"
        );
        Ok(Self { original, split })
    }

    pub(crate) fn second_base(&self) -> u32 {
        // User data addresses the uncompressed 32-byte guest descriptors.
        self.split as u32 * 32
    }

    fn variants(&self, kind: Kind, patch: Option<&Patch>) -> Vec<u32> {
        let n = self.original.len();
        let mut both = self.original.repeat(2);
        if let Some(patch) = patch {
            let (t0, t1) = both[n..].split_at_mut(self.split);
            patch.apply(kind, 0, t0);
            patch.apply(kind, 1, t1);
        }
        both
    }
}

pub(crate) struct Job<'a> {
    pub(crate) list: &'a HostList,
    pub(crate) pipeline: &'a HostPipeline,
    pub(crate) host: &'a HostHeap,
    pub(crate) param: u32,
    pub(crate) sample: Sample,
    pub(crate) inputs: Inputs,
    pub(crate) tables: Tables,
}

impl Job<'_> {
    fn upload(&self, slot: u32, words: &[u32]) -> Result<()> {
        let len = std::mem::size_of_val(words) as u64;
        let (upload, offset, _, ptr) = self
            .list
            .scratch_view(len)
            .context("reflection upload unavailable")?;
        // SAFETY: exactly len bytes of exclusive scratch memory on this list.
        unsafe {
            std::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), ptr, len as usize);
        }
        self.host.raw_at(slot, &upload, offset, len);
        Ok(())
    }
}

fn matrix(sample: Sample, prior: Sample) -> Result<[u32; 16]> {
    let m = sample.view.clip_to_clip_of(&prior.view);
    let f: [f32; 16] = std::array::from_fn(|i| m[i / 4][i % 4] as f32);
    ensure!(f.iter().all(|v| v.is_finite()), "invalid motion matrix");
    Ok(f.map(f32::to_bits))
}

pub(crate) fn record(
    kind: Kind,
    job: Job<'_>,
    mut single: impl FnMut() -> Option<u32>,
) -> Result<D3D12_GPU_DESCRIPTOR_HANDLE> {
    let device = &host::host().context("missing D3D12 host")?.device;
    let mut s = super::lock(&LANES[kind as usize]);
    let root = &job.pipeline.root;
    if s.pso.as_ref().is_none_or(|(key, _)| key != root) {
        s.reset();
        let pso = surfaces::pipeline(device, root, kind).inspect_err(|_| s.disabled = true)?;
        s.pso = Some((root.clone(), pso));
    }
    let sample = job.sample;
    let render = s.render;
    if !s
        .last
        .as_ref()
        .is_some_and(|f| f.compute == job.list.compute && gi::follows(sample, f.sample, 1))
    {
        s.reset();
    }
    let out = s.pool.reserve(device, kind, render)?;
    let prior = s.last.as_ref();
    let same = s.before.filter(|a| gi::follows(sample, *a, 2));
    let stamp = u32::try_from(sample.serial).context("reflection stamp overflow")?;
    ensure!(
        stamp != 0 && sample.eye < 2,
        "invalid reflection camera tag"
    );
    let mut slot = || single().context("out of reflection descriptors");
    let inputs = &job.inputs;
    let scale = inputs.scale;
    let n = kind.history().len();
    let mut data = [0u32; 12];
    data[..4].copy_from_slice(&inputs.history);
    data[4] = inputs.motion;
    for i in 0..n {
        data[i + 5] = slot()?;
        out.uav(device, job.host, data[i + 5], i);
    }
    data[9] = slot()?;
    out.uav(device, job.host, data[9], n);
    data[10] = u32::MAX;
    let flow = slot()?;
    out.uav(device, job.host, flow, n + 1);
    data[11] = slot()?;
    let mut params = [0u32; 48];
    params[0] = flow;
    params[1..3].copy_from_slice(&inputs.scale.map(f32::to_bits));
    params[3] = inputs.depth;
    params[4..20].copy_from_slice(&matrix(sample, prior.map_or(sample, |f| f.sample))?);
    params[20..36].copy_from_slice(&matrix(sample, same.unwrap_or(sample))?);
    let (ray_view, base) = inputs.ray_binding.unwrap_or((u32::MAX, 0));
    params[36] = ray_view;
    params[37] = base;
    params[38] = slot()?;
    job.host.raw_uav_at(params[38], &out.meta, 0, META_BYTES);
    params[39] = u32::MAX;
    params[40] = stamp;
    params[42] = sample.eye as u32;
    let patch = if let (Some(last), Some(history)) = (prior, same) {
        params[39] = slot()?;
        job.host
            .raw_at(params[39], &last.slot.meta, 0, TABLE_OFFSET);
        params[41] = last.sample.serial as u32;
        let vp = reproject::previous_vp(&inputs.vp, last.sample.view, history.view)
            .context("unrecognised projection in previous VP")?;
        let vp_slot = slot()?;
        job.upload(vp_slot, &vp)?;
        let rays = if inputs.ray_binding.is_some() {
            let index = slot()?;
            job.host.raw_at(index, &out.meta, 0, RAY_BYTES);
            Some(index)
        } else {
            None
        };
        data[10] = slot()?;
        last.slot.srv(device, job.host, data[10], n);
        let mut old = [0u32; 4];
        for (i, w) in old.iter_mut().take(n).enumerate() {
            *w = slot()?;
            last.slot.srv(device, job.host, *w, i);
        }
        let motion = slot()?;
        out.srv(device, job.host, motion, n + 1);
        Some(Patch {
            history: old,
            motion,
            vp: vp_slot,
            rays,
        })
    } else {
        None
    };

    // A CPU recording callback does not prove execution. Always provide
    // both complete lists. The prepass chooses on the GPU once it has
    // checked the preceding dispatch's stamp, eye, and camera data.
    let requested = patch.is_some();
    let count = job.tables.original.len() as u32;
    params[44] = slot()?;
    params[45] = count;
    job.upload(params[44], &job.tables.variants(kind, patch.as_ref()))?;
    job.upload(data[11], &params)?;
    let table = slot()?;
    job.host
        .raw_at(table, &out.meta, TABLE_OFFSET, u64::from(count) * 4);
    job.list
        .hold(Box::new((out.clone(), prior.map(|f| f.slot.clone()))));
    let (_, pso) = s.pso.as_ref().context("no reflection PSO")?;
    out.run(&job, pso, data);
    probe::record(device, job.list, kind, sample, &out.meta, s.calls + 1);
    s.before = prior.map(|f| f.sample);
    s.last = Some(Frame {
        sample,
        slot: out,
        compute: job.list.compute,
    });
    s.calls += 1;
    s.remaps[sample.eye] += u64::from(requested);
    if s.calls <= 6 || s.calls.is_multiple_of(300) {
        tracing::info!(
            ?kind,
            eye = sample.eye,
            serial = sample.serial,
            ?render,
            ?scale,
            requested,
            same = same.is_some(),
            left = s.remaps[0],
            right = s.remaps[1],
            dispatches = s.calls,
            "AER: RT history"
        );
    }
    Ok(job.host.gpu_handle(table))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_patch_the_two_temporal_resolves_and_their_private_inputs() {
        assert_eq!(Kind::of("63381c3250b287fa"), None);
        assert_eq!(Kind::of("34fb51b8a0312e82"), None);
        for hash in ["71883e40620a567a", "34992f2b65a789a5"] {
            let kind = Kind::of(hash).unwrap();
            let patch = Patch {
                history: [41, 42, 43, 44],
                motion: 54,
                vp: 48,
                rays: (kind == Kind::Opaque).then_some(49),
            };
            let mut t0 = [77; 130];
            let mut t1 = [77; 21];
            patch.apply(kind, 0, &mut t0);
            patch.apply(kind, 1, &mut t1);
            assert_eq!(t0[66], 54);
            assert_eq!(t0[94], 77);
            assert_eq!(t0[129], if kind == Kind::Opaque { 49 } else { 77 });
            assert_eq!((t1[1], t1[2], t1[13], t1[14]), (77, 77, 77, 77));
            assert_eq!(t1[kind.vp()], 48);
            assert_eq!(
                t1.iter().filter(|&&v| v != 77).count(),
                kind.history().len() + 1
            );
            for (i, &k) in kind.history().iter().enumerate() {
                assert_eq!(t1[k], 41 + i as u32);
            }
        }
    }

    #[test]
    fn rays_decode_the_translated_descriptor_without_reading_guest_memory() {
        let null = 1234;
        assert_eq!(ray_binding(null, null), None);
        assert_eq!(
            ray_binding(0x8123_4567, null),
            Some((larp_shader::emit::heap_view_slot(), 0x1234_5670))
        );
        assert_eq!(
            ray_binding(0x8000_0000, null),
            Some((larp_shader::emit::heap_view_slot(), 0))
        );
        assert_eq!(ray_binding(0x7fff_ffff, null), None);
    }

    #[test]
    fn t252_preserves_original_lists_and_only_changes_the_second_variant() {
        for kind in [Kind::Opaque, Kind::Alpha] {
            let at = |t: usize, k: usize| Some((t * 1000 + k) as u32);
            let tables = Tables::read(kind, at).unwrap();
            let n = 130 + kind.vp() + 1;
            assert_eq!(tables.second_base(), 130 * 32);
            assert_eq!(tables.original.len(), n);
            assert_eq!(tables.variants(kind, None), tables.original.repeat(2));
            let patch = Patch {
                history: [7001, 7002, 7003, 7004],
                motion: 7010,
                vp: 7011,
                rays: (kind == Kind::Opaque).then_some(7012),
            };
            let both = tables.variants(kind, Some(&patch));
            assert_eq!(both.len(), 2 * n);
            assert_eq!(both[..n], tables.original);
            assert_eq!(both[n + 66], patch.motion);
            assert_eq!(both[n + 129], patch.rays.unwrap_or(129));
            assert_eq!(both[n + 130 + kind.vp()], patch.vp);
            for (j, &k) in kind.history().iter().enumerate() {
                assert_eq!(both[n + 130 + k], patch.history[j]);
            }
            for k in 0..n {
                if k == 66
                    || (k == 129 && kind == Kind::Opaque)
                    || k == n - 1
                    || (k >= 130 && kind.history().contains(&(k - 130)))
                {
                    continue;
                }
                assert_eq!(both[n + k], both[k]);
            }
            for (bad_t, bad_k) in [(0, 129), (1, kind.vp()), (1, 17)] {
                assert!(
                    Tables::read(kind, |t, k| if (t, k) == (bad_t, bad_k) {
                        None
                    } else {
                        at(t, k)
                    })
                    .is_err()
                );
            }
        }
    }

    #[test]
    fn missing_history_rejects_the_whole_snapshot() {
        for kind in [Kind::Opaque, Kind::Alpha] {
            for &bad in kind.history() {
                let read = |t, k| {
                    if t == 1 && k == bad {
                        Some(999)
                    } else {
                        Some(100)
                    }
                };
                assert!(
                    Inputs::read(kind, 999, read, |_, _| panic!(
                        "missing SRV must reject first"
                    ))
                    .is_err()
                );
            }
        }
    }
}
