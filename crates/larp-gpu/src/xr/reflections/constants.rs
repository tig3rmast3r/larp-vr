//! Read the reflection resolve's title buffers without modifying their views.
//! The translated CBVs are raw SRVs with a zero base for a private heap slot.
use crate::descriptor::View;

const CB_LIMIT: usize = 64 * 1024;
const VP_END: usize = 416 + 64;

fn range(view: &View) -> Option<(u64, u64)> {
    match view {
        View::Constant(at, size) => Some((*at, u64::from(*size))),
        // A placed SRV can start part-way through its resource. Respect
        // FirstElement as well as the storage extent in the placed record.
        View::Placed(false, resource, desc) if resource[0] == 1 => {
            let base = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            let size = u64::from(resource[4]) | u64::from(resource[5]) << 32;
            let (at, len) = crate::descriptor::host::buffer_range(view)?;
            let available = size.checked_sub(at.checked_sub(base)?)?;
            Some((at, len.min(available)))
        }
        View::Shader(resource, Some(_)) if *resource != 0 => {
            crate::descriptor::host::buffer_range(view)
        }
        _ => None,
    }
}

fn copy(at: u64, bytes: &mut [u8]) -> Option<()> {
    let at = usize::try_from(at).ok()?;
    at.checked_add(bytes.len())?;
    // A readable CPU page can be stale if the GPU owns its current contents.
    if at == 0 || crate::regions::touches_taken(at, bytes.len()) {
        return None;
    }
    crate::host::read_into(at as *const u8, bytes).then_some(())
}

/// Preserve all title constants, including fields outside the matrix.
pub(super) fn read(view: &View) -> Option<Vec<u32>> {
    let (at, size) = range(view)?;
    let size = usize::try_from(size).ok()?;
    if !(VP_END..=CB_LIMIT).contains(&size) || !size.is_multiple_of(4) {
        return None;
    }
    let mut words = vec![0u32; size / 4];
    // SAFETY: exactly the initialized allocation, exclusively borrowed
    // during the copy. Every bit pattern is a valid u32.
    let bytes = unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast(), size) };
    copy(at, bytes)?;
    Some(words)
}

/// The title multiplies the signed RG values at T0[66] by these two
/// coefficients from the raw camera buffer T1[1] to get UV displacement.
pub(super) fn scale(view: &View) -> Option<[f32; 2]> {
    let (at, size) = range(view)?;
    if size < 84 {
        return None;
    }
    let mut bytes = [0; 8];
    copy(at.checked_add(76)?, &mut bytes)?;
    let factors = bytes.as_chunks::<4>().0;
    let scale = [factors[0], factors[1]].map(f32::from_le_bytes);
    scale.iter().all(|v| v.is_normal()).then_some(scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_cbv_and_signed_motion_scale() {
        let mut words = [0u32; 256];
        words[19] = (1.0f32 / 1280.).to_bits();
        words[20] = (-1.0f32 / 720.).to_bits();
        words[255] = 0xfe12_3456;
        let at = words.as_ptr() as u64;
        let view = View::Constant(at, size_of_val(&words) as u32);
        assert_eq!(read(&view).unwrap(), words);
        assert_eq!(scale(&view), Some([1. / 1280., -1. / 720.]));
        assert!(scale(&View::Constant(at, 80)).is_none());
        assert!(read(&View::Constant(at, 476)).is_none());
        assert!(read(&View::Constant(at, 65540)).is_none());
        assert!(read(&View::Constant(u64::MAX, 512)).is_none());
        words[20] = f32::NAN.to_bits();
        assert!(scale(&View::Constant(words.as_ptr() as u64, 84)).is_none());
    }
}
