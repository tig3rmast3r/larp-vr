//! Sparse sampling of the private cache after execution. Keep only the
//! counts and discard the readback when its host list retires.
use super::{REST, Sample, Slot, WRITE};
use crate::host::{HostList, transition};
use crate::xr::copy::committed;
use windows::Win32::Graphics::Direct3D12::*;

const ROWS: u64 = 5;
const STRIDE: u64 = 32;
const SRC: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_SOURCE;

#[derive(Default, Debug, PartialEq, Eq)]
struct Counts {
    written: u32,
    valid: u32,
    accumulated: u32,
    max_age: u32,
}

impl Counts {
    fn add(&mut self, words: [u32; 4], stamp: u32) {
        if words[0] != stamp {
            return;
        }
        self.written += 1;
        // The shader clears the entire metadata word for unsupported pixels.
        let age = words[3] & 15;
        if age != 0 && words[1] != 0 {
            self.valid += 1;
            self.accumulated += u32::from(age > 1);
            self.max_age = self.max_age.max(age);
        }
    }
}

struct Readback {
    buffer: ID3D12Resource,
    pixels: usize,
    stamp: u32,
    eye: usize,
    serial: u64,
}

impl Drop for Readback {
    fn drop(&mut self) {
        // HostList::hold retires after execution or on discard. Unsubmitted
        // lists cannot contribute matching stamps in fresh committed memory.
        let mut data = std::ptr::null_mut();
        let mut counts = Counts::default();
        // SAFETY: this resource is an exclusive readback of pixels * 32 bytes.
        // No GPU wait, locks or reference to GI state on the retirement path.
        unsafe {
            if self.buffer.Map(0, None, Some(&mut data)).is_err() || data.is_null() {
                tracing::warn!(
                    eye = self.eye,
                    serial = self.serial,
                    "AER: GI sample map failed"
                );
                return;
            }
            for i in 0..self.pixels {
                let ptr = data.cast::<u8>().add(i * STRIDE as usize);
                counts.add(ptr.cast::<[u32; 4]>().read_unaligned(), self.stamp);
            }
            self.buffer.Unmap(0, Some(&D3D12_RANGE::default()));
        }
        tracing::info!(
            eye = self.eye,
            serial = self.serial,
            pixels = self.pixels,
            written = counts.written,
            valid = counts.valid,
            accumulated = counts.accumulated,
            max_age = counts.max_age,
            "AER: GI sample"
        );
    }
}

/// Record copies only occasionally for each eye. Return true when we
/// performed the WRITE -> REST transition on behalf of the main dispatch.
pub(super) fn record(
    device: &ID3D12Device,
    list: &HostList,
    slot: &Slot,
    size: [u32; 2],
    sample: Sample,
    stamp: u32,
    available: u64,
) -> bool {
    if !tracing::enabled!(tracing::Level::INFO)
        || available == 0
        || (available != 4 && available != 24 && !available.is_multiple_of(150))
    {
        return false;
    }
    let [width, height] = size.map(u64::from);
    if height < ROWS || width == 0 || slot.bytes < height * width * STRIDE {
        return false;
    }
    let pitch = width * STRIDE;
    let Ok(buffer) = committed(
        device,
        D3D12_HEAP_TYPE_READBACK,
        &D3D12_RESOURCE_DESC {
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..crate::poolheap::buffer_desc(pitch * ROWS)
        },
        D3D12_RESOURCE_STATE_COPY_DEST,
    ) else {
        tracing::warn!("AER: GI sample allocation failed");
        return false;
    };
    // SAFETY: the source belongs to this dispatch. Both DIRECT and COMPUTE
    // lists can copy buffers. Every selected row is within the active extent.
    unsafe {
        list.list
            .ResourceBarrier(&[transition(&slot.resource, WRITE, SRC)]);
        for i in 0..ROWS {
            let y = (i + 1) * height / (ROWS + 1);
            list.list
                .CopyBufferRegion(&buffer, i * pitch, &slot.resource, y * pitch, pitch);
        }
        list.list
            .ResourceBarrier(&[transition(&slot.resource, SRC, REST)]);
    }
    list.hold(Box::new(Readback {
        buffer,
        pixels: (ROWS * width) as usize,
        stamp,
        eye: sample.eye,
        serial: sample.serial,
    }));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_count_live_surface_ages_from_this_dispatch() {
        let mut counts = Counts::default();
        for row in [
            [6, 1, 0, 0xff], // unsubmitted or stale
            [7, 0, 0, 0],    // cleared
            [7, 1, 0, 0xf1], // current only
            [7, 1, 0, 0xf3], // accumulated
            [7, 1, 0, 0x7f],
        ] {
            counts.add(row, 7);
        }
        assert_eq!(
            counts,
            Counts {
                written: 4,
                valid: 3,
                accumulated: 2,
                max_age: 15
            }
        );
    }
}
