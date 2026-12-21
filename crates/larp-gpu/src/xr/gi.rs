//! Two independent AER histories for the direct temporal GI dispatch. The
//! immediately preceding frame supplies geometry and motion only. All four
//! private descriptors are local to the list and the original PSO is left intact.
pub(crate) mod camera;
mod probe;

use crate::descriptor::host::HostHeap;
use crate::host::{self, HostList, transition};
use crate::pipeline::host::HostPipeline;
use anyhow::{Context, Result, ensure};
use camera::Sample;
use std::mem::ManuallyDrop;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::*;

const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
const WRITE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
const MAX_STORAGE: u64 = 512 << 20;
const MAX_SLOTS: usize = 10;
static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

pub(crate) fn counters() -> Option<[u64; 3]> {
    let s = STATE.try_lock().ok()?;
    Some([s.dispatches, s.available.iter().sum(), s.errors])
}

pub(crate) fn at_sr(pair: Option<(usize, u64)>, render: [u32; 2]) {
    camera::at_sr(pair);
    let mut state = super::lock(&STATE);
    if state.render != render || pair.is_none() {
        state.history = [None, None];
    }
    state.render = render;
}

#[repr(C)]
struct Constants {
    stamps: [u32; 4],
    prior: [[f32; 4]; 4],
    same: [[f32; 4]; 4],
}

const _: () = assert!(size_of::<Constants>() == 144);

struct Slot {
    resource: ID3D12Resource,
    bytes: u64,
}

impl Slot {
    fn new(device: &ID3D12Device, bytes: u64) -> Result<Self> {
        let mut resource = None;
        // SAFETY: private committed UAV-capable buffer, never aliased.
        unsafe {
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_NONE,
                &crate::poolheap::buffer_desc(bytes),
                REST,
                None,
                &mut resource,
            )?;
        }
        Ok(Self {
            resource: resource.context("missing GI buffer")?,
            bytes,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Grid {
    render: [u32; 2],
    groups: [u32; 3],
    compute: bool,
}

impl Grid {
    fn bytes(self) -> Option<u64> {
        let [w, h] = self.render;
        let [x, y, z] = self.groups;
        // The original console group covers 8x4. The replacement covers
        // 8x8, with surplus groups exiting at the active viewport boundary.
        if w == 0
            || h == 0
            || z != 1
            || x != w.div_ceil(8)
            || !(y == h.div_ceil(4) || y == h.div_ceil(8))
        {
            return None;
        }
        let bytes = u64::from(x) * 8 * u64::from(h.div_ceil(8)) * 8 * 32;
        (bytes <= MAX_STORAGE / 3).then_some(bytes)
    }
}

struct Frame {
    sample: Sample,
    grid: Grid,
    stamp: u32,
    slot: Arc<Slot>,
}

pub(crate) fn follows(current: Sample, old: Sample, age: u64) -> bool {
    current.eye == (old.eye ^ ((age & 1) as usize))
        && old.serial.checked_add(age) == Some(current.serial)
        && (current.view.aspect - old.view.aspect).abs() < 0.001
        && (current.view.fov - old.view.fov).abs() < 0.1
        && (current.view.near - old.view.near).abs() < 0.001
        && (current.view.far - old.view.far).abs() < 1.0
}

fn reprojection(current: Sample, old: Option<&Frame>) -> Result<[[f32; 4]; 4]> {
    let Some(old) = old else {
        return Ok([[0.; 4]; 4]);
    };
    let m = current
        .view
        .clip_to_clip_of(&old.sample.view)
        .map(|row| row.map(|v| v as f32));
    ensure!(
        m.iter().flatten().all(|v| v.is_finite()),
        "invalid reprojection"
    );
    Ok(m)
}

#[derive(Default)]
struct State {
    render: [u32; 2],
    pipeline: Option<(ID3D12RootSignature, ID3D12PipelineState)>,
    disabled: bool,
    pool: Vec<Arc<Slot>>,
    history: [Option<Frame>; 2],
    attempts: u64,
    dispatches: u64,
    available: [u64; 2],
    errors: u64,
}

impl State {
    fn prepare(&mut self, device: &ID3D12Device, root: &ID3D12RootSignature) -> Result<()> {
        if self.pipeline.as_ref().is_some_and(|(key, _)| key == root) {
            return Ok(());
        }
        self.history = [None, None];
        let code = include_bytes!(concat!(env!("OUT_DIR"), "/stereo_gi.dxil"));
        ensure!(
            code.starts_with(b"DXBC") && (1024..=262144).contains(&code.len()),
            "invalid GI shader"
        );
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: code.as_ptr().cast(),
                BytecodeLength: code.len(),
            },
            ..Default::default()
        };
        // SAFETY: the title's root signature and the loaded bytecode live through creation.
        let pso = unsafe { device.CreateComputePipelineState(&desc) };
        drop(ManuallyDrop::into_inner(desc.pRootSignature));
        self.pipeline = Some((root.clone(), pso?));
        tracing::info!("AER: GI pipeline");
        Ok(())
    }

    fn reserve(&mut self, device: &ID3D12Device, bytes: u64) -> Result<Arc<Slot>> {
        // The pool owns one reference. Both records and in-flight command
        // lists hold extra references until it is safe to overwrite a slot.
        self.pool
            .retain(|s| s.bytes == bytes || Arc::strong_count(s) > 1);
        if let Some(slot) = self
            .pool
            .iter()
            .find(|s| s.bytes == bytes && Arc::strong_count(s) == 1)
        {
            return Ok(slot.clone());
        }
        let total: u64 = self.pool.iter().map(|s| s.bytes).sum();
        ensure!(
            self.pool.len() < MAX_SLOTS && total + bytes <= MAX_STORAGE,
            "GI pool busy"
        );
        let slot = Arc::new(Slot::new(device, bytes)?);
        self.pool.push(slot.clone());
        Ok(slot)
    }

    fn record(
        &mut self,
        job: Job<'_>,
        sample: Sample,
        mut single: impl FnMut() -> Option<u32>,
    ) -> Result<()> {
        let Job {
            list,
            p,
            heap,
            param,
            groups,
        } = job;
        let grid = Grid {
            render: self.render,
            groups,
            compute: list.compute,
        };
        let bytes = grid.bytes().context("unexpected GI viewport")?;
        let device = &host::host().context("missing device")?.device;
        if let Err(e) = self.prepare(device, &p.root) {
            self.disabled = true;
            return Err(e.context("creating private GI pipeline"));
        }
        if self.history[0]
            .as_ref()
            .is_none_or(|f| f.grid != grid || !follows(sample, f.sample, 1))
        {
            self.history = [None, None];
        }
        let output = self.reserve(device, bytes)?;
        let prior = self.history[0].as_ref();
        let same = self.history[1]
            .as_ref()
            .filter(|f| f.grid == grid && follows(sample, f.sample, 2));
        // Never reuse a stamp after a skipped or unsubmitted list.
        let stamp = u32::try_from(self.attempts).context("GI stamp exhausted")?;
        let data = Constants {
            stamps: [
                stamp,
                prior.map_or(0, |f| f.stamp),
                same.map_or(0, |f| f.stamp),
                0,
            ],
            prior: reprojection(sample, prior)?,
            same: reprojection(sample, same)?,
        };
        let mut slot = || single().context("GI descriptor exhaustion");
        let indices = [slot()?, slot()?, slot()?, slot()?];
        let len = size_of::<Constants>() as u64;
        let (upload, offset, _, ptr) = list.scratch_view(len).context("GI upload exhaustion")?;
        // SAFETY: the scratch allocation is writable for exactly len bytes.
        unsafe {
            ptr.cast::<Constants>().write_unaligned(data);
        }
        heap.raw_uav_at(indices[0], &output.resource, 0, bytes);
        for (index, input) in [(indices[1], prior), (indices[2], same)] {
            if let Some(f) = input {
                heap.raw_at(index, &f.slot.resource, 0, bytes);
            } else {
                heap.null_raw_at(index);
            }
        }
        heap.raw_at(indices[3], &upload, offset, len);
        let (_, pipeline) = self.pipeline.as_ref().context("missing GI pipeline")?;
        list.keep(pipeline);
        list.hold(Box::new((
            output.clone(),
            prior.map(|f| f.slot.clone()),
            same.map(|f| f.slot.clone()),
        )));
        // SAFETY: same root and view heap as bind(), same user tables at
        // dwords 4 and 5. All private resources live until list retirement.
        unsafe {
            list.list
                .ResourceBarrier(&[transition(&output.resource, REST, WRITE)]);
            list.list.SetPipelineState(pipeline);
            list.list
                .SetComputeRoot32BitConstants(param, 4, indices.as_ptr().cast(), 0);
            list.list.Dispatch(groups[0], groups[1], groups[2]);
            let count = self.available[sample.eye] + 1;
            if same.is_none()
                || !probe::record(device, list, &output, grid.render, sample, stamp, count)
            {
                list.list
                    .ResourceBarrier(&[transition(&output.resource, WRITE, REST)]);
            }
            list.list.SetPipelineState(&p.pso);
        }
        self.dispatches += 1;
        self.available[sample.eye] += u64::from(same.is_some());
        if self.dispatches <= 6 || self.dispatches.is_multiple_of(300) {
            tracing::info!(
                eye = sample.eye, serial = sample.serial, ?groups, render = ?grid.render, bytes,
                previous = prior.is_some(), same = same.is_some(), left = self.available[0],
                right = self.available[1], dispatches = self.dispatches, slots = self.pool.len(),
                "AER: GI history"
            );
        }
        self.history[1] = self.history[0].take();
        self.history[0] = Some(Frame {
            sample,
            grid,
            stamp,
            slot: output,
        });
        Ok(())
    }
}

struct Job<'a> {
    list: &'a HostList,
    p: &'a HostPipeline,
    heap: &'a HostHeap,
    param: u32,
    groups: [u32; 3],
}

/// False leaves the original command, PSO and constants untouched.
pub(crate) fn dispatch(
    list: &HostList,
    p: &HostPipeline,
    heap: &HostHeap,
    param: u32,
    groups: [u32; 3],
    single: impl FnMut() -> Option<u32>,
) -> bool {
    let sample = camera::at_record();
    let mut state = super::lock(&STATE);
    static FIRST: OnceLock<()> = OnceLock::new();
    FIRST.get_or_init(
        || tracing::info!(?groups, render=?state.render, compute=list.compute, "AER: GI dispatch"),
    );
    let Some(sample) = sample.filter(|_| !state.disabled) else {
        state.history = [None, None];
        return false;
    };
    state.attempts += 1;
    let job = Job {
        list,
        p,
        heap,
        param,
        groups,
    };
    if let Err(error) = state.record(job, sample, single) {
        state.history = [None, None];
        state.errors += 1;
        if state.errors <= 3 || state.errors.is_multiple_of(300) {
            tracing::warn!(?error, ?groups, render = ?state.render, errors = state.errors, "AER: GI fallback");
        }
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_history_matches_the_promoted_gi_dispatch_with_padded_edges() {
        let grid = Grid {
            render: [1536, 1424],
            groups: [192, 356, 1],
            compute: false,
        };
        assert_eq!(grid.bytes(), Some(69_992_448));
        assert_eq!(
            Grid {
                groups: [192, 178, 1],
                ..grid
            }
            .bytes(),
            grid.bytes()
        );
        assert_eq!(
            Grid {
                groups: [192, 357, 1],
                ..grid
            }
            .bytes(),
            None
        );
        assert_eq!(
            Grid {
                render: [1535, 1423],
                ..grid
            }
            .bytes(),
            grid.bytes()
        );
        assert_eq!(
            Grid {
                groups: [192, 356, 2],
                ..grid
            }
            .bytes(),
            None
        );
    }
}
