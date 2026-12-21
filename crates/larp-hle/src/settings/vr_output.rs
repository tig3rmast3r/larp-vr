//! VR-only launch choice. Keep the saved label independent of the run's
//! output, so a headset change is picked up on the next launch.

use super::{Opt, Setting, size};
use larp_game::settings::Choice;
use std::sync::OnceLock;

const FALLBACK: (u32, u32) = (2688, 2496);

/// Extend only the VR menu and parser. Keep all fixed indices stable, and
/// never initialize OpenXR to build a menu or prepare shaders offline.
pub(super) fn definition(base: &'static Setting) -> &'static Setting {
    static CHOICES: OnceLock<Vec<Choice>> = OnceLock::new();
    static VR: OnceLock<Setting> = OnceLock::new();
    VR.get_or_init(|| {
        let choices = CHOICES.get_or_init(|| {
            let mut list = base.choices.to_vec();
            list.push(Choice { text: "auto", value: size(FALLBACK.0, FALLBACK.1) });
            list
        });
        Setting { choices, ..*base }
    })
}

pub(super) fn automatic(opt: &Opt) -> bool {
    match &opt.env {
        Some((text, _)) => text.eq_ignore_ascii_case("auto"),
        None => opt.running.is_some_and(|i| opt.def.choices[i].text == "auto"),
    }
}

// Bound allocations by the largest existing VR presets. A bad runtime
// response must never reach the packed width/height or back-buffer budget.
fn validate((w, h): (u32, u32)) -> Result<(u32, u32), String> {
    if (512..=6144).contains(&w) && (512..=5312).contains(&h) && w * h <= 5760 * 5312 {
        Ok((w, h))
    } else {
        Err(format!("OpenXR recommendation {w}x{h} outside the supported render extent"))
    }
}

pub(super) fn current() -> f64 {
    static OUTPUT: OnceLock<f64> = OnceLock::new();
    *OUTPUT.get_or_init(|| {
        let (w, h) = match larp_gpu::vr::openxr::recommended_size().and_then(validate) {
            Ok((w, h)) => {
                larp_gpu::vr::log_msg(&format!("vr: Auto resolution, OpenXR recommended scene {w}x{h} per eye"));
                (w, h)
            }
            Err(error) => {
                let (w, h) = FALLBACK;
                let msg = format!("vr: Auto resolution unavailable ({error}), using {w}x{h} for this run");
                larp_gpu::vr::log_msg(&msg);
                tracing::warn!("{msg}");
                FALLBACK
            }
        };
        size(w, h)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{file::File, options_for_mode, parse};
    use std::path::Path;

    #[test]
    fn auto_is_vr_only_and_respects_the_environment_and_restart() {
        let file = File::parse("[picture]\nresolution = AuTo\n");
        let option = |vr| options_for_mode(Path::new("settings.ini"), &file, vr)
            .into_iter().find(|o| o.def.key == "resolution").unwrap();
        let flat = option(false);
        assert!(flat.wanted.is_none());
        let mut vr = option(true);
        vr.env = None;
        assert!(automatic(&vr));
        assert_eq!(vr.text(vr.wanted), "auto");
        vr.env = Some(("3072x2848".into(), size(3072, 2848)));
        assert!(!automatic(&vr));
        assert_eq!(vr.written(), Some(size(3072, 2848)));
        vr.env = None;
        vr.wanted = parse(vr.def, "2688x2496").unwrap();
        assert!(automatic(&vr)); // F10 changes only the next run.
        vr.running = vr.wanted;
        assert!(!automatic(&vr));
        vr.env = Some(("AUTO".into(), 0.0));
        assert!(automatic(&vr));
    }

    #[test]
    fn accepts_non_preset_sizes_without_rounding() {
        assert_eq!(validate((2856, 2440)), Ok((2856, 2440)));
        assert_eq!(validate((2900, 2452)), Ok((2900, 2452)));
        assert!(validate((u32::MAX, 512)).is_err());
        assert!(validate((0, 0)).is_err());
    }
}
