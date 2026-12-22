//! The small performance panel: one line in the style of the others, the frame rate (and with frame
//! generation the rate shown), then unless hidden the frame time and the 1 % low.

use super::super::panels::{self, Part};
use super::super::perf::alternate_label;
use super::canvas::{Align, Canvas};
use super::paint::{O_CYAN, O_LABEL, O_WHITE, Snapshot};

/// The reference's height: layouts are drawn for a screen of this many pixels and scaled to the
/// screen's own.
const REF_H: f32 = 941.0;

/// Reference units to pixels for a screen `height` high.
pub(super) fn scale(height: u32) -> f32 {
    (height as f32 / REF_H).max(0.5)
}

fn output_label(output: u32, alternate: Option<&str>) -> Option<String> {
    match (output, alternate) {
        (1 | 2, Some(label)) => Some(format!("{label} {output}x")),
        (n, None) if n > 1 => Some("FG".into()),
        _ => None,
    }
}

/// The small panel: one line in the medium panel's style, the frame rate (and with frame
/// generation the rate shown), then unless hidden the frame time and the 1 % low.
pub(super) fn paint(s: &Snapshot, height: u32) -> Canvas {
    let k = scale(height) * panels::scale();
    let mut parts: Vec<(String, i32, [u8; 3])> = vec![
        (format!("{:.0}", s.fps), 600, O_WHITE),
        ("FPS".into(), 400, O_LABEL),
    ];
    let alternate = (crate::vr::active() && crate::vr::alternate_selected() && !crate::vr::screen_view()).then(alternate_label);
    if let Some(label) = output_label(s.generation.0, alternate) {
        parts.push((label, 400, O_LABEL));
        parts.push((format!("{:.0}", s.screen_fps), 600, O_CYAN));
    }
    if crate::vr::active() {
        let fov_pct = crate::vr::foveated_dlss_pct();
        if fov_pct < 100 {
            let label = if crate::vr::eye_gaze_uv().1 { "ET-FOV" } else { "FOV" };
            parts.push((label.into(), 400, O_LABEL));
            parts.push((format!("{fov_pct}%"), 600, O_CYAN));
        }
    }
    if panels::shows(Part::SmallDetail) {
        parts.push((format!("{:.1}", s.frame_ms), 600, O_WHITE));
        parts.push(("ms".into(), 400, O_LABEL));
        if s.counted {
            parts.push(("1%".into(), 400, O_LABEL));
            parts.push((format!("{:.0}", s.low1_fps), 600, O_WHITE));
        }
    }
    let size = 18.0;
    let pad = 14.0;
    let gaps: Vec<f32> = parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            if i == 0 {
                0.0
            } else if p.1 == 600
                && parts[i - 1].1 == 400
                && parts[i - 1].0 != "FG"
                && !alternate.is_some_and(|label| parts[i - 1].0.starts_with(label))
                && parts[i - 1].0 != "FOV"
                && parts[i - 1].0 != "ET-FOV"
                && parts[i - 1].0 != "1%"
            {
                14.0
            } else {
                6.0
            }
        })
        .collect();
    // Drawn on a wide picture first, then cut to what it took: the same room at both ends.
    let h = ((16.0 + 18.0) * k).ceil() as u32;
    let mut c = Canvas::new((1400.0 * k).ceil() as u32, h);
    c.k = k;
    let mut x = pad;
    for (i, (t, weight, colour)) in parts.iter().enumerate() {
        x += gaps[i];
        // (Each text's middle on the box's: the figures are drawn larger than the size asked,
        // `canvas::FIGURES`, and Bahnschrift sits a little lower in its cell.)
        let (drawn, lift) = if *weight >= 600 {
            (size * super::canvas::FIGURES, 1.5)
        } else {
            (size, 0.0)
        };
        let mid = (8.0 + 9.0) - lift;
        x += c.text(
            x * k,
            (mid - drawn * 0.62) * k,
            size * k,
            *weight,
            *colour,
            1.0,
            Align::Left,
            t,
        ) / k;
    }
    let w = (((x + pad) * k).ceil() as u32).min(c.w);
    let mut out = Canvas::new(w, h);
    out.k = k;
    for row in 0..h {
        let from = (row * c.w * 4) as usize;
        let to = (row * w * 4) as usize;
        out.px[to..to + (w * 4) as usize].copy_from_slice(&c.px[from..from + (w * 4) as usize]);
    }
    out
}

#[test]
fn alternate_labels_match_the_stereo_output_multiplier() {
    for label in ["OFA AER", "Hybrid AER", "OFA fallback"] {
        assert_eq!(output_label(0, Some(label)), None);
        assert_eq!(output_label(1, Some(label)), Some(format!("{label} 1x")));
        assert_eq!(output_label(2, Some(label)), Some(format!("{label} 2x")));
    }
    assert_eq!(output_label(1, None), None);
    assert_eq!(output_label(2, None).as_deref(), Some("FG"));
}
