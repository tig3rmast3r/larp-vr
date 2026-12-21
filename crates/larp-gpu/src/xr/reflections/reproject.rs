//! Private copy of the title's previous view-projection constant buffer.
//! See shaders/replace/34fb51b8a0312e82.compute.hlsl: the four rows at
//! +416 multiply [world_position - current_camera_position, 1] on the right.
use crate::dlssfg::View;

const START: usize = 416 / size_of::<u32>();
const END: usize = START + 16;
type Matrix = [[f64; 4]; 4];

fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| a[r][k] * b[k][c]).sum()))
}

fn valid_view(v: &View) -> bool {
    let inverse = |a: &Matrix, b: &Matrix| {
        multiply(a, b).iter().enumerate().all(|(r, row)| {
            row.iter().enumerate().all(|(c, &x)| {
                let expected = if r == c { 1. } else { 0. };
                (x - expected).abs() < 0.02
            })
        })
    };
    v.near > 0.
        && v.far > v.near
        && v.far.is_finite()
        && (0.01..3.1).contains(&v.fov)
        && (0.1..10.).contains(&v.aspect)
        && v.to_clip[0][0] > 0.
        && v.to_clip[1][1] > 0.
        && v.to_clip[2][3] == -1.
        && v.to_clip[3][3] == 0.
        && v.to_clip[3][2] != 0.
        && inverse(&v.to_clip, &v.from_clip)
        && inverse(&v.to_world, &v.from_world)
}

// The spatial parts of XYW are scaled right, up and forward. Allow small
// off-axis offsets (including jitter) but reject a stale or unrelated CBV.
fn valid_projection(m: &Matrix, view: &View) -> bool {
    let scales = [view.to_clip[0][0], view.to_clip[1][1], 1.0];
    let cols = [0, 1, 3];
    m.iter().flatten().all(|v| (*v as f32).is_finite())
        && (0..3).all(|i| {
            (i..3).all(|j| {
                let dot: f64 = (0..3).map(|r| m[r][cols[i]] * m[r][cols[j]]).sum();
                let target = if i == j { 1. } else { 0. };
                (dot / (scales[i] * scales[j]) - target).abs() < 0.1
            })
        })
}

/// Reproject the current camera-relative world through the previous frame
/// (opposite eye) into the previous image of the same eye. Preserve the
/// title's origin and any offsets it baked into the XY columns.
pub(super) fn previous_vp(words: &[u32], previous: View, same: View) -> Option<Vec<u32>> {
    let block = words.get(START..END)?;
    let mut m: Matrix = std::array::from_fn(|r| {
        std::array::from_fn(|c| f64::from(f32::from_bits(block[4 * r + c])))
    });
    if !valid_view(&previous) || !valid_view(&same) || !valid_projection(&m, &previous) {
        return None;
    }

    // The title reads only .xyw, so .z may be unused. A zero clip Z would
    // unproject to the wrong homogeneous coordinate and lose eye translation.
    // For the perspective matrix in View::of_dispatch, clip W = -camera Z.
    // Reconstruct Z with full precision before multiplying by the inverse.
    let [a, b] = [previous.to_clip[2][2], previous.to_clip[3][2]];
    for (r, row) in m.iter_mut().enumerate() {
        row[2] = -a * row[3] + if r == 3 { b } else { 0. };
    }
    let result = multiply(&m, &previous.clip_to_clip_of(&same));
    if !valid_projection(&result, &same) {
        return None;
    }
    let mut copy = words.to_vec();
    for (dst, x) in copy[START..END].iter_mut().zip(result.iter().flatten()) {
        *dst = (*x as f32).to_bits();
    }
    Some(copy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dlssfg::Camera;

    fn view(at: [f32; 3], yaw: f32) -> View {
        let (s, c) = yaw.sin_cos();
        let camera = Camera {
            matrix: [
                [c, 0., -s, 0.],
                [0., 1., 0., 0.],
                [s, 0., c, 0.],
                [at[0], at[1], at[2], 1.],
            ],
            near: 0.05,
            far: 1000.,
            fov_degrees: 60.,
            aspect: 1.,
        };
        View::of_dispatch(&camera, [camera.far, camera.near], 60f32.to_radians(), true).unwrap()
    }

    // Direct projection from the current origin into the target camera,
    // independent of the clip-to-clip path being tested.
    fn projection(v: &View, origin: [f64; 3]) -> Matrix {
        let mut m = [[0.; 4]; 4];
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] = v.to_world[j][i] * v.to_clip[j][j];
            }
            m[i][3] = -v.to_world[2][i];
        }
        for j in 0..4 {
            m[3][j] = v.to_clip[3][j]
                + (0..3)
                    .map(|k| (origin[k] - v.to_world[3][k]) * m[k][j])
                    .sum::<f64>();
        }
        m
    }

    fn buffer(m: Matrix) -> Vec<u32> {
        let mut words = vec![0x7fc0_0001; END + 12];
        for (dst, x) in words[START..END].iter_mut().zip(m.iter().flatten()) {
            *dst = (*x as f32).to_bits();
        }
        words
    }

    fn check(words: &[u32], want: Matrix) {
        for (&bits, &v) in words[START..END].iter().zip(want.iter().flatten()) {
            let actual = f64::from(f32::from_bits(bits));
            assert!((actual - v).abs() < 1e-5, "{actual} != {v}");
        }
    }

    #[test]
    fn identity_preserves_the_projection_and_every_other_word() {
        let v = view([12., 3., 1.], 0.);
        let m = projection(&v, [12.5, 3.2, 1.3]);
        let src = buffer(m);
        let dst = previous_vp(&src, v, v).unwrap();
        check(&dst, m);
        assert_eq!(&dst[..START], &src[..START]);
        assert_eq!(&dst[END..], &src[END..]);
    }

    #[test]
    fn missing_depth_keeps_the_eye_baseline_and_world_translation() {
        let previous = view([199.966, 4., 1.], 0.);
        let same = view([200.034, 4.1, 0.7], 0.);
        let origin = [200.034, 4., 1.];
        let mut m = projection(&previous, origin);
        for row in &mut m {
            row[2] = 0.;
        }
        let src = buffer(m);
        check(
            &previous_vp(&src, previous, same).unwrap(),
            projection(&same, origin),
        );
        assert_eq!(src, buffer(m));
    }

    #[test]
    fn turning_and_moving_projects_into_the_earlier_same_eye() {
        let previous = view([21.3, 5., -15.], 0.45);
        let same = view([21.8, 4., -13.1], -0.27);
        let origin = [21., 4.5, -12.];
        let src = buffer(projection(&previous, origin));
        check(
            &previous_vp(&src, previous, same).unwrap(),
            projection(&same, origin),
        );
    }

    #[test]
    fn rejects_truncated_nonfinite_degenerate_and_overflowing_inputs() {
        let v = view([0.; 3], 0.);
        let src = buffer(projection(&v, [0.; 3]));
        assert!(previous_vp(&src[..END - 1], v, v).is_none());
        assert!(previous_vp(&buffer([[0.; 4]; 4]), v, v).is_none());
        for bad in [f32::NAN, f32::INFINITY, f32::MAX] {
            let mut words = src.clone();
            words[START] = bad.to_bits();
            assert!(previous_vp(&words, v, v).is_none());
        }
        let mut bad = v;
        bad.from_clip[2][3] = f64::NAN;
        assert!(previous_vp(&src, bad, v).is_none());
        bad = v;
        bad.from_world[0] = bad.from_world[1];
        assert!(previous_vp(&src, v, bad).is_none());
        let far = view([f32::MAX, 0., 0.], 0.);
        assert!(previous_vp(&src, v, far).is_none());
    }
}
