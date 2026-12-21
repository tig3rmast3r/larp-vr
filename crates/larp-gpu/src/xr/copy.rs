use anyhow::{Context, Result};
use windows::Win32::Graphics::Direct3D12::*;

pub(super) fn committed(
    device: &ID3D12Device,
    heap: D3D12_HEAP_TYPE,
    desc: &D3D12_RESOURCE_DESC,
    initial: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource> {
    let mut resource = None;
    // SAFETY: the device and both descriptions live through the call.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: heap,
                CreationNodeMask: 1,
                VisibleNodeMask: 1,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            desc,
            initial,
            None,
            &mut resource,
        )?;
    }
    resource.context("D3D12 returned no XR copy resource")
}
