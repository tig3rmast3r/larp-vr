//! Match consecutive real eye copies before Alternate AER interpolation.
use super::SharedFrame;
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug)]
pub(super) struct Pass {
    pub serial: u64,
    pub swap: bool,
    pub reset: bool,
}

// Both the generated picture and its delayed real endpoint carry an
// explicit eye from the native pacer. Alternate gameplay never does.
pub(super) fn flat_submit(alternate: bool, flat: bool, pacer_eye: Option<usize>) -> bool {
    alternate && (flat || pacer_eye.is_some())
}

fn combine(first: Pass, second: Pass, swap: bool) -> Option<Pass> {
    (first.swap == swap && second.swap == swap && first.serial.checked_add(1) == Some(second.serial))
        .then_some(second)
}

// Keep ordinary AER available while the upscaler has no valid eye stamp.
pub(super) fn tagged(eyes: &[VecDeque<SharedFrame>; 2], completed: u64) -> bool {
    eyes.iter().filter_map(|q| q.iter().rev().find(|f| f.fence_val <= completed))
        .max_by_key(|f| f.fence_val).is_some_and(|f| f.alternate_input.is_some())
}

// Alternate AER uses a sliding window: L0,R1 then R1,L2 then L2,R3.
// Never infer a missing eye from fence parity. Pass.serial also advances
// across skipped copies, preventing an old image from entering fresh flow.
pub(super) fn select_alternate(
    eyes: &[VecDeque<SharedFrame>; 2],
    completed: u64,
    swap: bool,
    drain: Option<u64>,
) -> Option<(SharedFrame, SharedFrame, Pass)> {
    if completed == u64::MAX { return None; }
    let newest = eyes.iter().flatten().filter(|f| f.fence_val <= completed)
        .max_by_key(|f| f.fence_val)?;
    let target = drain.filter(|last| {
        last.checked_add(1) == Some(newest.fence_val)
            && newest.alternate_input.is_some_and(|p| !p.reset && p.swap == swap)
    }).unwrap_or(newest.fence_val);
    let at = |i: usize| eyes[i].iter().rev().find(|f| f.fence_val <= target);
    let (l, r) = (at(0)?, at(1)?);
    let (held, fresh) = if l.fence_val < r.fence_val { (l, r) } else { (r, l) };
    if fresh.fence_val != target || held.fence_val.checked_add(1) != Some(target)
        || held.is_gen || fresh.is_gen || held.slot == fresh.slot
        || held.pose_ms.abs_diff(fresh.pose_ms) >= 250
        || (l.width, l.height, l.format) != (r.width, r.height, r.format)
        || (l.width, l.height, l.format) != (newest.width, newest.height, newest.format)
    {
        return None;
    }
    let pass = combine(held.alternate_input?, fresh.alternate_input?, swap)?;
    // A cut on the older sample was already handled when it arrived.
    Some((l.clone(), r.clone(), pass))
}

pub(super) struct Selection {
    pub eyes: [SharedFrame; 2],
    pub pass: Pass,
    pub catch_up: bool,
}

// Two completed copies can become visible in one display tick. At 2x, keep
// the intervening eye and omit its extra phase. The newest copy stays in
// the mailbox for the next tick. Never queue another pair outside the lock.
pub(super) fn select_for_display(
    eyes: &[VecDeque<SharedFrame>; 2],
    completed: u64,
    swap: bool,
    drain: Option<u64>,
    previous_2x: Option<(u64, u64)>, // last displayed copy and producer serial
) -> Option<Selection> {
    let (l, r, pass) = select_alternate(eyes, completed, swap, drain)?;
    let newest = l.fence_val.max(r.fence_val);
    if let Some((copy, serial)) = previous_2x
        && copy.checked_add(2) == Some(newest)
        && serial.checked_add(2) == Some(pass.serial)
        && !pass.reset
        && let Some((a, b, step)) = select_alternate(eyes, newest - 1, swap, None)
        && !step.reset
        && step.serial.checked_add(1) == Some(pass.serial)
    {
        return Some(Selection { eyes: [a, b], pass: step, catch_up: true });
    }
    Some(Selection { eyes: [l, r], pass, catch_up: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternate_never_combines_gaps_reversed_passes_or_swaps() {
        for swap in [true, false] {
            let a = Pass { serial: 71, swap, reset: true };
            let b = Pass { serial: 72, swap, reset: false };
            assert!(!combine(a, b, swap).unwrap().reset);
            assert!(combine(a, Pass { reset: true, ..b }, swap).unwrap().reset);
            assert!(combine(a, b, !swap).is_none());
            assert!(combine(b, a, swap).is_none());
            assert!(combine(a, Pass { serial: 74, ..b }, swap).is_none());
            assert!(combine(a, Pass { swap: !swap, ..b }, swap).is_none());
        }
    }
}
