//! Native NoFilter, ported from funkyraptorzz/funk-larp (apps/larp/src/timecycle.rs).
//! All four groups default to off. Install the update hook before starting
//! the title so F10 can enable and disable them from the next frame.
//!
//! How (game build 1.0.2.1): each frame the title copies the weather's
//! timecycle values into one array of floats, one per variable, then
//! applies its timecycle modifiers on top. One detour on that update
//! (`update`) runs it, then writes each asked group's values into the
//! array, so they hold over every modifier; the next frame starts again
//! from the weather's values, so disabling a group restores the game defaults
//! on the next frame. A variable's place in the array comes from the
//! title's own name table (joaat hash of the name, index).
//!
//! The values (18 in four groups, by their names in the title's timecycle
//! files) are the ones nofilter.luau (github.com/letilav0 nofilter, for
//! VISE) holds; the code addresses are found by VISE's own patterns for
//! the build (`profiles/1.0.2.1.json` `hooks.timecycle_vars`, VISE
//! `core/include/vise/timecycle_vars.hpp`): `update`, `apply` and its
//! `frame_owner` (+0x2480 the array), `register` and its `names` and
//! `name_count`.
//!
//! VISE also hooks the timecycle update. Leave its hook alone if its core
//! is loaded, and refuse a changed prologue even if no VISE module is found.
//! Lens flare suppression uses a different call site and can run independently.

use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::rain::mapped;
use larp_game::settings::{NOFILTER_COLOR, NOFILTER_GRAIN, NOFILTER_LENS, NOFILTER_VIGNETTE, ScreenEffect};
use larp_hle::settings::{NOFILTER_HOOK_OTHER_CODE, NOFILTER_HOOK_PLACED, set_nofilter_hook};

/// Build 1.0.2.1 (`larp_game::KNOWN_BUILDS`), the one VISE's patterns are for.
const BUILD_1_0_2_1: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The timecycle update (VISE `hooks.timecycle_vars` `update`), its first six
/// bytes (`push r15; push r14; push r12`, VISE's `update_move_len`) masked:
/// they are compared with [`UPDATE_PROLOGUE`] after the function is found.
const UPDATE: &str = "?? ?? ?? ?? ?? ?? 56 57 53 48 83 EC 48 C5 F8 29 74 24 30 C5 FA 2A 05 ?? ?? ?? ?? C5 FA 59 05 ?? ?? ?? ?? C5 FA 11 05 ?? ?? ?? ?? E8 ?? ?? ?? ?? 8B 80 CC 01 00 00";
/// The title's own first instructions of the update: whole, five bytes or
/// more, no RIP-relative operand, no branch.
const UPDATE_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54];
/// The modifiers' apply: `lea r9, [rip+frame_owner]` at +0x1D (its rel32 at
/// +0x20), and the loop's store `vmovss [r9+r11*4+0x2480], xmm3`.
const APPLY: &str = "56 85 C9 0F 8E ?? ?? ?? ?? C5 FA 10 05 ?? ?? ?? ?? 48 8B 05 ?? ?? ?? ?? 89 C9 45 31 C0 4C 8D 0D ?? ?? ?? ?? 4C 8D 15 ?? ?? ?? ?? C5 F0 57 C9 48 C1 E1 02 48 8D 0C 49 C5 FA 5C C2 EB ?? C5 E2 59 DA C5 DA 59 E0 C5 DA 5F DB 0F 1F 80 00 00 00 00 C4 81 7A 11 9C 99 80 24 00 00";
const APPLY_FRAME_OWNER_REL32: usize = 0x20;
const FRAME_OFFSET: usize = 0x2480;
/// The name table's fill: `movzx r8d, word [rip+name_count]` (rel32 at
/// +0x52) and `mov rax, [rip+names]` (rel32 at +0x77).
const REGISTER: &str = "56 57 53 48 83 EC 20 C6 05 ?? ?? ?? ?? 01 48 89 0D ?? ?? ?? ?? C5 F8 10 02 0F B7 15 ?? ?? ?? ?? C5 F8 11 05 ?? ?? ?? ?? 66 81 FA ?? ?? 77 ?? 0F B7 15 ?? ?? ?? ?? B9 ?? ?? ?? ?? E8 ?? ?? ?? ?? 0F B7 15 ?? ?? ?? ?? 48 8B 0D ?? ?? ?? ?? 44 0F B7 05 ?? ?? ?? ?? BE 04 00 00 00 31 FF C6 05 ?? ?? ?? ?? 00 66 41 39 D0 74 ?? 49 89 C9 45 0F B7 D0 41 FF C0 48 8B 05 ?? ?? ?? ?? 66 44 89 05 ?? ?? ?? ?? 8B 0C 31 48 83 C6 18 42 89 0C D0 42 89 7C D0 04";
const REGISTER_NAME_COUNT_REL32: usize = 0x52;
const REGISTER_NAMES_REL32: usize = 0x77;
/// The most names read from the title's table (1,407 in build 1.0.2.1;
/// VISE's `timecycle_max_vars`): a larger count is a table that isn't there.
const MAX_VARS: usize = 8192;

/// One value a group holds: the variable's name in the title's timecycle
/// files, its neutral value, and its group's bit.
#[derive(Debug, Clone, Copy)]
pub struct Hold {
    pub name: &'static str,
    pub value: f32,
    pub group: u8,
}

const fn h(name: &'static str, value: f32, group: u8) -> Hold {
    Hold { name, value, group }
}

/// nofilter.luau's 18 values: vignette 11, colour filter 2, film grain 1,
/// lens effects 4.
pub const HOLDS: [Hold; 18] = [
    // The vignette, and the screen gradient: a colour multiplier for the
    // top, middle and bottom of the screen (1 none) and the dynamic edge
    // darkening the title's effects switch on (0 none).
    h("postfx_vignette_intensity", 0.0, NOFILTER_VIGNETTE),
    h("postfx_grad_top_col_mult", 1.0, NOFILTER_VIGNETTE),
    h("postfx_grad_middle_col_mult", 1.0, NOFILTER_VIGNETTE),
    h("postfx_grad_bottom_col_mult", 1.0, NOFILTER_VIGNETTE),
    h("postfx_grad_top_dynamic_mult", 0.0, NOFILTER_VIGNETTE),
    h("postfx_grad_middle_dynamic_mult", 0.0, NOFILTER_VIGNETTE),
    h("postfx_grad_bot_dynamic_mult", 0.0, NOFILTER_VIGNETTE),
    h("postfx_grad_left_dynamic_mult", 0.0, NOFILTER_VIGNETTE),
    h("postfx_grad_center_dynamic_mult", 0.0, NOFILTER_VIGNETTE),
    h("postfx_grad_right_dynamic_mult", 0.0, NOFILTER_VIGNETTE),
    h("postfx_grad_dynamic_contrast_heuristic_enable", 0.0, NOFILTER_VIGNETTE),
    // The warm yellow/green tint of the colour temperature.
    h("color_temperature_target", 0.0, NOFILTER_COLOR),
    h("color_temperature_tint", 0.0, NOFILTER_COLOR),
    // Film grain.
    h("postfx_noise", 0.0, NOFILTER_GRAIN),
    // Chromatic aberration and lens distortion.
    h("chrom_aberration_coeff", 0.0, NOFILTER_LENS),
    h("chrom_aberration_coeff2", 0.0, NOFILTER_LENS),
    h("lens_dist_coeff", 0.0, NOFILTER_LENS),
    h("lens_dist_cube_coeff", 0.0, NOFILTER_LENS),
];

/// The title's hash of a name (Jenkins one-at-a-time, ASCII lowercased).
pub const fn joaat(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut hash: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        hash = hash.wrapping_add(bytes[i].to_ascii_lowercase() as u32);
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
        i += 1;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash.wrapping_add(hash << 15)
}

/// The holds of the groups in `mask`.
pub fn held(mask: u8) -> impl Iterator<Item = &'static Hold> {
    HOLDS.iter().filter(move |h| h.group & mask != 0)
}

/// Where the title keeps what the hook reads and writes.
struct At {
    /// The frame's array of floats.
    frame: usize,
    /// How many floats from `frame` on lie in the image.
    capacity: usize,
    /// The pointer to the name table (`{ hash: u32, index: u32 }` entries).
    names: usize,
    /// Its entry count, a u16.
    name_count: usize,
}

static AT: OnceLock<At> = OnceLock::new();
static ORIG_UPDATE: AtomicUsize = AtomicUsize::new(0);

/// A pattern as VISE writes them: hex bytes, `??` any byte.
fn pattern(text: &str) -> Vec<Option<u8>> {
    text.split_whitespace()
        .map(|t| if t == "??" { None } else { Some(u8::from_str_radix(t, 16).expect("a hex byte")) })
        .collect()
}

/// Require one match across the entire image, including other code sections.
fn find_unique(code: &[&[u8]], pat: &[Option<u8>]) -> Option<usize> {
    let (anchor, first) = pat.iter().enumerate().find_map(|(i, b)| b.map(|b| (i, b)))?;
    let mut found = None;
    for hay in code {
        let Some(last) = hay.len().checked_sub(pat.len()) else { continue };
        for at in memchr::memchr_iter(first, &hay[anchor..=last + anchor]) {
            if pat.iter().zip(&hay[at..]).all(|(p, &b)| p.is_none_or(|p| p == b)) {
                if found.is_some() {
                    return None;
                }
                found = Some(hay.as_ptr() as usize + at);
            }
        }
    }
    found
}

/// The address a rel32 at `at` points to (the instruction ends with it).
///
/// # Safety
/// `at` must be readable for four bytes.
unsafe fn rel32_target(at: usize) -> usize {
    // SAFETY: by contract.
    let rel = unsafe { (at as *const i32).read_unaligned() };
    (at + 4).wrapping_add_signed(rel as isize)
}

/// Called after loading the profile and before starting any title thread.
pub(super) fn install(blake3_hex: &str, image: &larp_loader::LoadedImage) {
    let mask = larp_hle::settings::nofilter_mask();
    let remove_flares = !larp_hle::settings::screen_effect_kept(ScreenEffect::LensFlare);
    if !blake3_hex.eq_ignore_ascii_case(BUILD_1_0_2_1) {
        if mask != 0 || remove_flares {
            tracing::warn!("NoFilter and lens flare suppression require title build 1.0.2.1");
        }
        return;
    }
    if remove_flares {
        // SAFETY: the exact hash was verified above and the title has not started yet.
        match unsafe { larp_loader::lens_flare::disable(image) } {
            Ok(()) => tracing::info!("lens flare suppression enabled"),
            Err(e) => tracing::warn!("lens flare suppression skipped: {e}"),
        }
    }
    if AT.get().is_some() {
        return;
    }
    if crate::mods::vise_loaded() {
        set_nofilter_hook(NOFILTER_HOOK_OTHER_CODE);
        tracing::info!("nofilter: VISE is loaded, leaving timecycle overrides to it");
        return;
    }
    let base = image.base();
    let image_size = image.info().size_of_image as usize;
    let mut code = Vec::new();
    for section in &image.info().sections {
        // IMAGE_SCN_MEM_EXECUTE
        if section.characteristics & 0x2000_0000 == 0 {
            continue;
        }
        let (rva, size) = (section.rva as usize, section.virtual_size as usize);
        if rva.checked_add(size).is_none_or(|end| end > image_size) {
            tracing::warn!("nofilter: invalid code section, leaving timecycle unchanged");
            return;
        }
        // SAFETY: executable section of the mapped and verified title image.
        code.push(unsafe { std::slice::from_raw_parts((base + rva) as *const u8, size) });
    }
    let at_update = find_unique(&code, &pattern(UPDATE));
    let at_apply = find_unique(&code, &pattern(APPLY));
    let at_register = find_unique(&code, &pattern(REGISTER));
    drop(code);
    let (Some(update), Some(apply), Some(register)) = (at_update, at_apply, at_register) else {
        tracing::warn!(
            update = at_update.is_some(),
            apply = at_apply.is_some(),
            register = at_register.is_some(),
            "nofilter: the timecycle code was not found once each; nothing placed"
        );
        return;
    };
    // SAFETY: the rel32 fields lie inside the matched patterns, in the image.
    let (frame, names, name_count) = unsafe {
        (
            rel32_target(apply + APPLY_FRAME_OWNER_REL32).wrapping_add(FRAME_OFFSET),
            rel32_target(register + REGISTER_NAMES_REL32),
            rel32_target(register + REGISTER_NAME_COUNT_REL32),
        )
    };
    let end = base + image_size;
    let inside = |at: usize, len: usize| at >= base && at.checked_add(len).is_some_and(|e| e <= end);
    if !inside(frame, 4) || !frame.is_multiple_of(4) || !mapped(frame, 4, true)
        || !inside(names, 8) || !names.is_multiple_of(8) || !mapped(names, 8, false)
        || !inside(name_count, 2) || !name_count.is_multiple_of(2) || !mapped(name_count, 2, false)
    {
        tracing::warn!("nofilter: invalid title timecycle addresses, leaving the update untouched");
        return;
    }
    // SAFETY: the update's start, found in the mapped image.
    let prologue = unsafe { std::slice::from_raw_parts(update as *const u8, UPDATE_PROLOGUE.len()) };
    if prologue != UPDATE_PROLOGUE {
        tracing::info!(
            prologue = ?prologue,
            "nofilter: the timecycle update is hooked already (VISE's timecycle overrides or another mod); left to it, nothing placed"
        );
        set_nofilter_hook(NOFILTER_HOOK_OTHER_CODE);
        return;
    }
    let capacity = ((end - frame) / 4).min(MAX_VARS);
    if AT.set(At { frame, capacity, names, name_count }).is_err() {
        return;
    }
    // SAFETY: build 1.0.2.1's timecycle update, its first six bytes whole
    // instructions without a branch or RIP-relative operand (compared by
    // `detour` before it writes), before any title thread runs.
    match unsafe { larp_loader::detour(update, &UPDATE_PROLOGUE, &[], hook_update as *const () as usize, &ORIG_UPDATE) } {
        Ok(()) => {
            set_nofilter_hook(NOFILTER_HOOK_PLACED);
            let (update_at, frame_at) = (format!("title+{:#x}", update - base), format!("title+{:#x}", frame - base));
            tracing::info!(
                update = %update_at,
                frame = %frame_at,
                mask,
                values = held(mask).count(),
                "nofilter: timecycle hook placed (the nofilter_* rows apply live)"
            );
        }
        Err(larp_loader::DetourError::OtherCode(_)) => {
            set_nofilter_hook(NOFILTER_HOOK_OTHER_CODE);
            tracing::warn!("nofilter: another module changed the timecycle update, leaving it untouched");
        }
        Err(e) => tracing::warn!("nofilter: timecycle update at title+{:#x} not detoured: {e}", update - base),
    }
}

/// The title's timecycle update, then the asked groups' neutral values over
/// what its modifiers left.
extern "system" fn hook_update(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: set by `detour` before the hook can be reached; the title's
    // update, whose arguments are passed through as they came.
    let orig: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(ORIG_UPDATE.load(Ordering::Acquire)) };
    let result = orig(a, b, c, d);
    let mask = larp_hle::settings::nofilter_mask();
    if mask != 0
        && let Some(at) = AT.get()
        && let Some(indices) = indices(at)
    {
        apply_groups(mask, &indices, |index, value| {
            // SAFETY: `index` is below `capacity`, so inside the image's
            // frame array, which only this thread writes during the update.
            unsafe { ((at.frame as *mut f32).add(index)).write_volatile(value) };
        });
    }
    result
}

fn apply_groups(mask: u8, indices: &[u32; HOLDS.len()], mut write: impl FnMut(usize, f32)) {
    for (hold, &index) in HOLDS.iter().zip(indices) {
        if hold.group & mask != 0 && index != u32::MAX {
            write(index as usize, hold.value);
        }
    }
}

type Indices = [u32; HOLDS.len()];

/// Registration can publish the count before all names have been populated.
/// Keep known slots active while retrying missing ones. Once complete, the
/// render thread takes no lock and never scans the table again.
fn indices(at: &At) -> Option<Indices> {
    static COMPLETE: OnceLock<Indices> = OnceLock::new();
    static PROBE: Mutex<Probe> = Mutex::new(Probe { wait: 0, last: None });
    if let Some(found) = COMPLETE.get() {
        return Some(*found);
    }
    let mut probe = PROBE.lock().ok()?;
    let found = probe.poll(|| resolve_indices(at))?;
    if !found.contains(&u32::MAX) {
        let _ = COMPLETE.set(found);
    }
    Some(found)
}

struct Probe {
    wait: u8,
    last: Option<Indices>,
}

impl Probe {
    fn poll(&mut self, resolve: impl FnOnce() -> Option<Indices>) -> Option<Indices> {
        if self.wait == 0 {
            self.wait = 63;
            if let Some(found) = resolve()
                && self.last != Some(found)
            {
                let held = found.iter().filter(|&&slot| slot != u32::MAX).count();
                tracing::info!(held, of = HOLDS.len(), "nofilter: timecycle values resolved");
                self.last = Some(found);
            }
        } else {
            self.wait -= 1;
        }
        self.last
    }
}

fn resolve_indices(at: &At) -> Option<Indices> {
    // SAFETY: both lie in the image (checked at install).
    let (table, count) = unsafe {
        (
            (at.names as *const usize).read_volatile(),
            usize::from((at.name_count as *const u16).read_volatile()),
        )
    };
    if !table.is_multiple_of(4) || count == 0 || count > MAX_VARS || !mapped(table, count * 8, false) {
        return None;
    }
    // SAFETY: `count` entries of two u32 each, committed and readable (just checked).
    let entries = unsafe { std::slice::from_raw_parts(table as *const [u32; 2], count) };
    let mut found = [u32::MAX; HOLDS.len()];
    for (slot, hold) in found.iter_mut().zip(&HOLDS) {
        let hash = joaat(hold.name);
        if let Some(&[_, index]) = entries.iter().find(|e| e[0] == hash)
            && (index as usize) < at.capacity.min(count)
            && mapped(at.frame + index as usize * 4, 4, true)
        {
            *slot = index;
        }
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_game::settings::NOFILTER_ALL;

    #[test]
    fn incomplete_registration_retries_without_dropping_working_slots() {
        let mut probe = Probe { wait: 0, last: None };
        let complete = std::array::from_fn(|i| i as u32);
        let mut partial = complete;
        partial[2] = u32::MAX;
        assert_eq!(probe.poll(|| Some(partial)), Some(partial));
        for _ in 0..63 {
            assert_eq!(probe.poll(|| panic!("too early")), Some(partial));
        }
        assert_eq!(probe.poll(|| Some(complete)), Some(complete));
    }

    #[test]
    fn joaat_matches_the_titles_hashes() {
        // Constants the layer already relies on (`larp_hle::mousehook`).
        assert_eq!(joaat("pause_menu"), 0x01c4_6ad2);
        assert_eq!(joaat("hud_quick_select"), 0x2c79_0e9c);
        assert_eq!(joaat("shop_menu"), 0x4ce0_2008);
        assert_eq!(joaat("postfx_vignette_intensity"), 0xc51c_8494);
        assert_eq!(joaat("color_temperature_target"), 0x9130_f059);
        assert_eq!(joaat("postfx_noise"), 0xaa4d_2860);
        assert_eq!(joaat("lens_dist_coeff"), 0xafa3_5938);
        assert_eq!(joaat("POSTFX_NOISE"), joaat("postfx_noise"), "lowercased");
        assert_eq!(joaat(""), 0);
    }

    #[test]
    fn the_four_groups_hold_eleven_two_one_and_four_values() {
        let count = |bit| HOLDS.iter().filter(|h| h.group == bit).count();
        assert_eq!(count(NOFILTER_VIGNETTE), 11);
        assert_eq!(count(NOFILTER_COLOR), 2);
        assert_eq!(count(NOFILTER_GRAIN), 1);
        assert_eq!(count(NOFILTER_LENS), 4);
        assert!(HOLDS.iter().all(|h| h.group.count_ones() == 1 && h.group & NOFILTER_ALL == h.group));
        assert_eq!(held(0).count(), 0, "nothing held when every group is off");
        assert_eq!(held(NOFILTER_ALL).count(), 18);
        assert_eq!(held(NOFILTER_COLOR | NOFILTER_GRAIN).count(), 3);
        let mut hashes: Vec<u32> = HOLDS.iter().map(|h| joaat(h.name)).collect();
        hashes.sort_unstable();
        hashes.dedup();
        assert_eq!(hashes.len(), 18, "no two names share a hash");
    }

    #[test]
    fn only_enabled_and_resolved_groups_override_the_current_frame() {
        let mut indices = std::array::from_fn(|i| (HOLDS.len() - 1 - i) as u32);
        let grain = HOLDS.iter().position(|h| h.name == "postfx_noise").unwrap();
        let grain_slot = indices[grain] as usize;
        let mut frame = [2.0; HOLDS.len()];
        apply_groups(NOFILTER_GRAIN, &indices, |at, value| frame[at] = value);
        assert_eq!(frame[grain_slot], 0.0);
        assert_eq!(frame.iter().filter(|&&value| value != 2.0).count(), 1);
        // The title fills the next frame before calling the override.
        frame.fill(3.0);
        apply_groups(0, &indices, |at, value| frame[at] = value);
        assert_eq!(frame, [3.0; HOLDS.len()]);
        indices[grain] = u32::MAX;
        apply_groups(NOFILTER_GRAIN | NOFILTER_COLOR, &indices, |at, value| frame[at] = value);
        assert_eq!(frame[grain_slot], 3.0);
        assert_eq!(frame.iter().filter(|&&value| value == 0.0).count(), 2);
    }

    #[test]
    fn the_neutral_values_are_nofilters() {
        for h in &HOLDS {
            let want = if h.name.ends_with("_col_mult") { 1.0 } else { 0.0 };
            assert_eq!(h.value, want, "{}", h.name);
        }
        assert_eq!(HOLDS.iter().filter(|h| h.value == 1.0).count(), 3, "top, middle and bottom gradient");
    }

    #[test]
    fn the_patterns_parse_and_their_rel32_fields_are_wildcards() {
        let update = pattern(UPDATE);
        assert!(update[..UPDATE_PROLOGUE.len()].iter().all(Option::is_none), "the prologue is compared, not scanned");
        assert_eq!(update[UPDATE_PROLOGUE.len()], Some(0x56));
        let apply = pattern(APPLY);
        assert_eq!(apply[APPLY_FRAME_OWNER_REL32 - 3..APPLY_FRAME_OWNER_REL32], [Some(0x4C), Some(0x8D), Some(0x0D)]);
        assert!(apply[APPLY_FRAME_OWNER_REL32..APPLY_FRAME_OWNER_REL32 + 4].iter().all(Option::is_none));
        assert_eq!(&apply[apply.len() - 4..], &[Some(0x80), Some(0x24), Some(0x00), Some(0x00)], "+0x2480");
        let register = pattern(REGISTER);
        assert_eq!(register[REGISTER_NAME_COUNT_REL32 - 4..REGISTER_NAME_COUNT_REL32], [Some(0x44), Some(0x0F), Some(0xB7), Some(0x05)]);
        assert_eq!(register[REGISTER_NAMES_REL32 - 3..REGISTER_NAMES_REL32], [Some(0x48), Some(0x8B), Some(0x05)]);
        for at in [REGISTER_NAME_COUNT_REL32, REGISTER_NAMES_REL32] {
            assert!(register[at..at + 4].iter().all(Option::is_none));
        }
    }

    #[test]
    fn a_pattern_is_found_only_when_it_matches_once() {
        let pat = pattern("?? 57 ?? 56");
        let zero = [0x00, 0x57, 0x11, 0x56, 0x99];
        let one = [0x99, 0x41, 0x57, 0x41, 0x56];
        assert_eq!(find_unique(&[&zero], &pat), Some(zero.as_ptr() as usize));
        assert_eq!(find_unique(&[&one], &pat), Some(one.as_ptr() as usize + 1));
        assert_eq!(find_unique(&[&zero, &one], &pat), None, "two different sections");
        assert_eq!(find_unique(&[&[0x41, 0x57, 0x41, 0x56, 0x41, 0x57, 0x41, 0x56]], &pat), None, "twice");
        assert_eq!(find_unique(&[&[0x41, 0x57, 0x41, 0x55]], &pat), None);
        assert_eq!(find_unique(&[&[0x57]], &pat), None, "shorter than the pattern");
    }

    #[test]
    fn a_hooked_prologue_is_not_the_titles() {
        // VISE's NearHook writes a near jump over the first bytes.
        let hooked = [0xE9, 0x10, 0x20, 0x30, 0x40, 0x54];
        assert_ne!(hooked, UPDATE_PROLOGUE);
    }
}
