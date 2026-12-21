//! Sparse readback of the GPU's descriptor selection. This identifies the
//! inputs offered to the resolve, not how many pixels accepted their history.
use super::Kind;
use crate::host::{HostList, transition};
use crate::xr::{copy::committed, gi::camera::Sample};
use windows::Win32::Graphics::Direct3D12::*;

// snapshot.hlsl writes uint4(current stamp, observed prior stamp, flags, eye).
const STATUS: u64 = 864;
const BYTES: u64 = 16;
const READY: u32 = 63;
const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
const SRC: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_SOURCE;

fn due(count: u64) -> bool {
    matches!(count, 4 | 5 | 8 | 9) || (count >= 150 && count % 150 <= 1)
}

fn selected([current, previous, flags, observed_eye]: [u32; 4], serial: u64, eye: usize) -> bool {
    flags == READY
        && eye < 2
        && observed_eye as usize == eye
        && u64::from(current) == serial
        && previous != 0
        && u64::from(previous) + 1 == serial
}

struct Readback {
    buffer: ID3D12Resource,
    kind: Kind,
    eye: usize,
    serial: u64,
}

impl Drop for Readback {
    fn drop(&mut self) {
        // HostList retires this copy after GPU completion or discards it.
        // A discarded list leaves the fresh readback unstamped.
        let mut data = std::ptr::null_mut();
        // SAFETY: this committed readback contains exactly one uint4.
        // No pointer survives Unmap and there is no wait on the queue.
        let status = unsafe {
            if self.buffer.Map(0, None, Some(&mut data)).is_err() || data.is_null() {
                tracing::warn!(
                    kind = ?self.kind,
                    eye = self.eye,
                    serial = self.serial,
                    "AER: RT sample map failed"
                );
                return;
            }
            let words = data.cast::<[u32; 4]>().read_unaligned();
            self.buffer.Unmap(0, Some(&D3D12_RANGE::default()));
            words
        };
        let [current, previous, flags, observed_eye] = status;
        tracing::info!(
            kind = ?self.kind,
            eye = self.eye,
            serial = self.serial,
            flags,
            selected = selected(status, self.serial, self.eye),
            current,
            previous,
            observed_eye,
            "AER: RT sample"
        );
    }
}

pub(super) fn record(
    device: &ID3D12Device,
    list: &HostList,
    kind: Kind,
    sample: Sample,
    meta: &ID3D12Resource,
    count: u64,
) {
    if !due(count) || !tracing::enabled!(tracing::Level::INFO) {
        return;
    }
    // SAFETY: meta is the live private scratch resource held by this list.
    let desc = unsafe { meta.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER || desc.Width < STATUS + BYTES {
        tracing::warn!(?kind, "AER: RT sample invalid metadata buffer");
        return;
    }
    let Ok(buffer) = committed(
        device,
        D3D12_HEAP_TYPE_READBACK,
        &D3D12_RESOURCE_DESC {
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..crate::poolheap::buffer_desc(BYTES)
        },
        D3D12_RESOURCE_STATE_COPY_DEST,
    ) else {
        tracing::warn!(?kind, "AER: RT sample allocation failed");
        return;
    };
    // SAFETY: the snapshot dispatch left meta in READ. Both ranges fit,
    // and the resolve sees the same state after the copy on this list.
    unsafe {
        list.list.ResourceBarrier(&[transition(meta, READ, SRC)]);
        list.list.CopyBufferRegion(&buffer, 0, meta, STATUS, BYTES);
        list.list.ResourceBarrier(&[transition(meta, SRC, READ)]);
    }
    list.hold(Box::new(Readback {
        buffer,
        kind,
        eye: sample.eye,
        serial: sample.serial,
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_adjacent_dispatches_during_startup_and_steady_state() {
        let counts: Vec<_> = (0..=302).filter(|&n| due(n)).collect();
        assert_eq!(counts, [4, 5, 8, 9, 150, 151, 300, 301]);
    }

    #[test]
    fn only_a_verified_pair_selects_same_eye_inputs() {
        assert!(selected([40, 39, 63, 0], 40, 0));
        assert!(selected([41, 40, 63, 1], 41, 1));
        assert!(!selected([41, 0, 7, 1], 41, 1)); // warmup
        assert!(!selected([0; 4], 41, 1)); // discarded
        assert!(!selected([41, 40, 31, 1], 41, 1));
        assert!(!selected([41, 39, 63, 1], 41, 1));
        assert!(!selected([42, 40, 63, 1], 41, 1));
        assert!(!selected([41, 40, 63, 0], 41, 1));
        assert!(!selected([41, 40, 63, 2], 41, 2));
        assert!(!selected([1, 0, 63, 1], 1, 1));
        assert!(!selected([0, u32::MAX, 63, 1], 1 << 32, 1));
    }
}
