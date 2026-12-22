//! Optional lens flare suppression for title build 1.0.2.1.
//!
//! Ported from funkyraptorzz/funk-larp (crates/larp-loader/src/vi_patch.rs),
//! based on Darner (tyr0nsur/Darner) and ZiZc3's VI-Patch / VIda. Keep the
//! original performance modifiers and apply PhotoMode_LensFlaresMin at full
//! strength each frame. If the title has no such modifier the call is skipped.

use crate::DetourError;

/// `mov rcx, [rip+...] ; call +0x494eb0`: the lens-flare slot's call.
const FLARE_CALL_AT: usize = 0x49_4dc4;
const FLARE_CALL: [u8; 12] = [0x48, 0x8b, 0x0d, 0xc5, 0xab, 0x6e, 0x0a, 0xe8, 0xe0, 0x00, 0x00, 0x00];

/// Last image location referenced, the pointer loaded just before the call.
const FLARE_CONTEXT: usize = 0xab7_f990;
/// The function it calls (performance mode's modifiers).
const FLARE_SLOT: usize = 0x49_4eb0;
/// Finds a modifier by hash in a set.
const FIND: usize = 0x49_4d20;
/// Applies a modifier to this frame.
const APPLY: usize = 0x52a_9890;
/// The modifier set.
const SET: usize = 0xab4_68c0;
/// A 1.0 (`f32`) in the title's constants.
const ONE: usize = 0x5fc_6ed8;
/// `joaat("photomode_lensflaresmin")`.
const LENS_FLARES_MIN: u32 = 0x17e9_ad94;

/// Builds the lens-flare stub for an image at `base`, placed at `stub`:
/// `sub rsp, 28h`, calls `FLARE_SLOT`, looks up `PhotoMode_LensFlaresMin`,
/// applies it with weight `1.0`, then `add rsp, 28h ; ret`.
fn flare_stub(stub: usize, base: usize) -> Option<Vec<u8>> {
    fn rel(code: &mut Vec<u8>, stub: usize, to: usize) -> Option<()> {
        let end = stub + code.len() + 4;
        code.extend(i32::try_from(to as i64 - end as i64).ok()?.to_le_bytes());
        Some(())
    }
    let mut code = vec![0x48, 0x83, 0xec, 0x28, 0xe8];
    rel(&mut code, stub, base + FLARE_SLOT)?;
    code.extend([0x48, 0x8d, 0x0d]);
    rel(&mut code, stub, base + SET)?;
    code.push(0xba);
    code.extend(LENS_FLARES_MIN.to_le_bytes());
    code.push(0xe8);
    rel(&mut code, stub, base + FIND)?;
    code.extend([0x48, 0x85, 0xc0, 0x0f, 0x84]);
    let hole = code.len();
    code.extend([0; 4]);
    code.extend([0x48, 0x89, 0xc1, 0xc5, 0xfa, 0x10, 0x0d]);
    rel(&mut code, stub, base + ONE)?;
    code.extend([0x41, 0xb8, 0xff, 0xff, 0xff, 0xff, 0xe8]);
    rel(&mut code, stub, base + APPLY)?;
    let skipped = (code.len() - hole - 4) as i32;
    code[hole..hole + 4].copy_from_slice(&skipped.to_le_bytes());
    code.extend([0x48, 0x83, 0xc4, 0x28, 0xc3]);
    Some(code)
}

/// Reject a truncated image and any change to the original load or call.
fn supported_site(size: usize, bytes: &[u8]) -> bool {
    size >= FLARE_CONTEXT + size_of::<usize>() && bytes == FLARE_CALL
}

/// Apply the modifier before the first title thread starts.
///
/// # Safety
/// The caller has verified the original hash for 1.0.2.1. The image is
/// mapped for the life of the title and no thread executes this site yet.
pub unsafe fn disable(image: &crate::LoadedImage) -> Result<(), DetourError> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, PAGE_EXECUTE_READ, VirtualFree, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let base = image.base();
    let size = image.info().size_of_image as usize;
    let site = base + FLARE_CALL_AT;
    if size < FLARE_CALL_AT + FLARE_CALL.len() {
        return Err(DetourError::OtherCode(site));
    }
    // SAFETY: the load and call are in the code of the verified image.
    let bytes = unsafe { std::slice::from_raw_parts(site as *const u8, FLARE_CALL.len()) };
    if !supported_site(size, bytes) {
        return Err(DetourError::OtherCode(site));
    }

    let page = crate::tls::near(base, size).map_err(|_| DetourError::NoRoom(site))?;
    let stub = page as usize;
    let install = || {
        let code = flare_stub(stub, base).ok_or(DetourError::Reach(site))?;
        let mut old = 0;
        // SAFETY: the fresh 4 KiB page is private until the call below.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
            if VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut old) == 0
                || FlushInstructionCache(GetCurrentProcess(), page.cast(), code.len()) == 0
            {
                return Err(DetourError::Protect(stub));
            }
        }
        let call = site + 7;
        let to_stub = i32::try_from(stub as i64 - (call + 5) as i64).map_err(|_| DetourError::Reach(stub))?;
        let mut replacement = FLARE_CALL;
        replacement[8..].copy_from_slice(&to_stub.to_le_bytes());
        // SAFETY: full instructions at the verified site. Recheck both before
        // committing, so a change by another mod leaves its code untouched.
        unsafe { crate::patch(site, &FLARE_CALL, &replacement) }
    };
    let result = install();
    if result.is_err() {
        // SAFETY: the title was never redirected to our private page.
        unsafe { VirtualFree(page.cast(), 0, MEM_RELEASE) };
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shorter_images_or_other_mods_leave_the_site_alone() {
        let size = FLARE_CONTEXT + size_of::<usize>();
        assert!(supported_site(size, &FLARE_CALL));
        assert!(!supported_site(size - 1, &FLARE_CALL));
        for i in 0..FLARE_CALL.len() {
            let mut other = FLARE_CALL;
            other[i] ^= 1;
            assert!(!supported_site(size, &other));
        }
    }

    #[test]
    fn unreachable_addresses_never_truncate() {
        assert!(flare_stub(0x1_0000_0000, 0x2_0000_0000).is_none());
    }

    /// Where the rel32 at `at` of `code`, placed at `stub`, goes.
    fn target(code: &[u8], stub: usize, at: usize) -> usize {
        (stub as i64 + at as i64 + 4 + i64::from(i32::from_le_bytes(code[at..at + 4].try_into().unwrap()))) as usize
    }

    #[test]
    fn the_flare_stub_calls_the_slot_then_applies_the_modifier() {
        let base = 0x1_4000_0000;
        let stub = base + 0x0f00_0000;
        let code = flare_stub(stub, base).unwrap();
        assert_eq!(target(&code, stub, 5), base + FLARE_SLOT);
        assert_eq!(target(&code, stub, 12), base + SET);
        assert_eq!(&code[17..21], &LENS_FLARES_MIN.to_le_bytes());
        assert_eq!(target(&code, stub, 22), base + FIND);
        assert_eq!(target(&code, stub, 42), base + ONE);
        assert_eq!(target(&code, stub, 53), base + APPLY);
        // The je lands on the epilogue.
        assert_eq!(target(&code, stub, 31), stub + code.len() - 5);
        assert_eq!(&code[code.len() - 5..], &[0x48, 0x83, 0xc4, 0x28, 0xc3]);
        // The title's own call goes to the slot.
        assert_eq!(target(&FLARE_CALL, FLARE_CALL_AT, 3), FLARE_CONTEXT);
        assert_eq!(target(&FLARE_CALL, FLARE_CALL_AT, 8), FLARE_SLOT);
    }
}
