//! Private per-list snapshots of the previous image. Nothing here changes
//! the state of a title resource, including its original history textures.
use super::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
const WRITE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
const COLOR: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
const FLAGS: DXGI_FORMAT = DXGI_FORMAT_R32_UINT;
const MOTION: DXGI_FORMAT = DXGI_FORMAT_R16G16_FLOAT;

impl Kind {
    fn formats(self) -> &'static [DXGI_FORMAT] {
        // Snapshot outputs in T1 selection order, then flow/depth and composed MV.
        match self {
            Kind::Opaque => &[
                COLOR,
                DXGI_FORMAT_R32_FLOAT,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                FLAGS,
                COLOR,
                MOTION,
            ],
            Kind::Alpha => &[COLOR, FLAGS, COLOR, MOTION],
        }
    }
}

pub(super) struct Slot {
    size: [u32; 2],
    textures: Vec<ID3D12Resource>,
    pub(super) meta: ID3D12Resource,
    bytes: u64,
}

impl Slot {
    fn new(device: &ID3D12Device, kind: Kind, size: [u32; 2], bytes: u64) -> Result<Self> {
        let mut textures = Vec::new();
        for &format in kind.formats() {
            let resource = super::super::copy::committed(
                device,
                D3D12_HEAP_TYPE_DEFAULT,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(size[0]),
                    Height: size[1],
                    MipLevels: 1,
                    DepthOrArraySize: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    ..Default::default()
                },
                READ,
            )?;
            textures.push(resource);
        }
        let meta = super::super::copy::committed(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            &crate::poolheap::buffer_desc(META_BYTES),
            READ,
        )?;
        Ok(Self {
            meta,
            size,
            textures,
            bytes,
        })
    }

    pub(super) fn srv(&self, device: &ID3D12Device, heap: &HostHeap, slot: u32, index: usize) {
        // SAFETY: committed textures have one mip and a typed format. The
        // dynamic descriptor is unique and the list holds the allocation.
        unsafe {
            device.CreateShaderResourceView(&self.textures[index], None, heap.cpu(slot));
        }
    }

    pub(super) fn uav(&self, device: &ID3D12Device, heap: &HostHeap, slot: u32, index: usize) {
        // SAFETY: single-mip texture with ALLOW_UNORDERED_ACCESS, no counter.
        unsafe {
            device.CreateUnorderedAccessView(
                &self.textures[index],
                None::<&ID3D12Resource>,
                None,
                heap.cpu(slot),
            );
        }
    }

    pub(super) fn run(&self, job: &Job<'_>, pso: &ID3D12PipelineState, data: [u32; 12]) {
        let barriers = |from, to| {
            self.textures
                .iter()
                .chain([&self.meta])
                .map(|texture| host::transition(texture, from, to))
                .collect::<Vec<_>>()
        };
        let cmd = &job.list.list;
        job.list.keep(pso);
        // SAFETY: bind set the title heap, b0 and the very same root used
        // at PSO creation. The caller restores b0 before ExecuteIndirect.
        unsafe {
            cmd.ResourceBarrier(&barriers(READ, WRITE));
            cmd.SetPipelineState(pso);
            cmd.SetComputeRoot32BitConstants(job.param, 12, data.as_ptr().cast(), 0);
            cmd.Dispatch(self.size[0].div_ceil(8), self.size[1].div_ceil(8), 1);
            cmd.ResourceBarrier(&barriers(WRITE, READ));
            cmd.SetPipelineState(&job.pipeline.pso);
        }
    }
}

#[derive(Default)]
pub(super) struct Pool(Vec<Arc<Slot>>);

impl Pool {
    pub(super) fn reserve(
        &mut self,
        device: &ID3D12Device,
        kind: Kind,
        size: [u32; 2],
    ) -> Result<Arc<Slot>> {
        ensure!(
            size[0] > 0 && size[1] > 0 && size[0] <= 7680 && size[1] <= 4320,
            "invalid render extent"
        );
        // Pool, current input and GPU lists all hold independent references.
        self.0
            .retain(|s| s.size == size || Arc::strong_count(s) > 1);
        if let Some(slot) = self
            .0
            .iter()
            .find(|s| s.size == size && Arc::strong_count(s) == 1)
        {
            return Ok(slot.clone());
        }
        let bytes = 65536
            + u64::from(size[0])
                * u64::from(size[1])
                * match kind {
                    Kind::Opaque => 32,
                    Kind::Alpha => 24,
                };
        let resident: u64 = self.0.iter().map(|s| s.bytes).sum();
        ensure!(
            self.0.len() < 8 && resident + bytes <= (512 << 20),
            "reflection pool busy"
        );
        let slot = Arc::new(Slot::new(device, kind, size, bytes)?);
        self.0.push(slot.clone());
        Ok(slot)
    }
}

pub(super) fn pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    kind: Kind,
) -> Result<ID3D12PipelineState> {
    let code: &[u8] = match kind {
        Kind::Opaque => include_bytes!(concat!(env!("OUT_DIR"), "/reflection-p35-opaque.dxil")),
        Kind::Alpha => include_bytes!(concat!(env!("OUT_DIR"), "/reflection-p35-alpha.dxil")),
    };
    ensure!(
        code.starts_with(b"DXBC") && (1024..=262144).contains(&code.len()),
        "invalid reflection shader"
    );
    use std::mem::ManuallyDrop;
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: ManuallyDrop::new(Some(root.clone())),
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: code.as_ptr().cast(),
            BytecodeLength: code.len(),
        },
        ..Default::default()
    };
    // SAFETY: root signature and code are live throughout PSO creation.
    let pso = unsafe { device.CreateComputePipelineState(&desc) };
    drop(ManuallyDrop::into_inner(desc.pRootSignature));
    Ok(pso?)
}
