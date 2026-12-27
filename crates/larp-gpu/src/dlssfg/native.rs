//! Per-eye DLSS-G for Native and Alternate AER. Resources live until the
//! display worker retires the VR fence, including after a partial NGX failure.
use super::*;
use crate::vr::{DepthSnapshot, vr_log};

#[derive(Default)]
pub(crate) struct Stereo {
    features: [Option<NgxDlssFeature>; 2],
    outputs: [Vec<ID3D12Resource>; 2],
    prev: Option<[View; 2]>,
    checked: bool,
    logged: bool,
}

fn allowed(count: u32, most: u32, unlock: bool) -> bool {
    (1..=MOST_GENERATED).contains(&count) && (count <= most || unlock)
}

fn camera(d: &DepthSnapshot, size: [u32; 2]) -> Option<Camera> {
    Some(Camera {
        matrix: d.cam_mtx?,
        near: d.near,
        far: d.far,
        fov_degrees: d.fov_rad.to_degrees(),
        aspect: size[0] as f32 / size[1] as f32,
    })
}

fn input(d: &DepthSnapshot, size: [u32; 2]) -> Option<(Inputs, View)> {
    let depth = d.depth.as_deref()?;
    let vectors = d.motion.as_deref()?;
    let cam = camera(d, size)?;
    let desc = unsafe { [depth.GetDesc(), vectors.GetDesc()] };
    if d.reset
        || d.render.contains(&0)
        || desc
            .iter()
            .any(|t| t.Width < d.render[0] as u64 || t.Height < d.render[1])
        || d.motion_scale.iter().any(|s| !s.is_finite() || *s == 0.0)
        || d.jitter.iter().any(|s| !s.is_finite())
    {
        return None;
    }
    let data = Inputs {
        serial: d.seq,
        nr_epoch: 0,
        copies: Arc::new(InputCopies {
            depth: depth.clone(),
            vectors: vectors.clone(),
            made_for: desc,
        }),
        render: d.render,
        vectors_size: d.render,
        vectors_scale: d.motion_scale,
        jitter: d.jitter,
        reset: false,
        planes: [d.near, d.far],
        fov: d.fov_rad,
        depth_inverted: d.depth_inverted,
        vectors_jittered: d.vectors_jittered,
        vectors_at_output: false,
        per_eye_vectors: true,
        camera: Some(cam),
        consumed: Default::default(),
    };
    let view = View::of(&cam, &data)?;
    Some((data, view))
}

// Both timelines use the same pixel-space vectors and depth contract.
fn record_eye(
    list: &ID3D12GraphicsCommandList,
    feature: &NgxDlssFeature,
    color: &ID3D12Resource,
    outputs: &[ID3D12Resource],
    made: Made,
    inputs: &Inputs,
    view: &View,
    previous: Option<&View>,
    count: u32,
    i: usize,
) -> Result<(), String> {
    let pictures = Pictures {
        kept: color.clone(),
        generated: outputs.to_vec(),
        over: Vec::new(),
        over_for: Vec::new(),
        made_for: made.picture,
    };
    let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let pre: Vec<_> = pictures
        .generated
        .iter()
        .map(|o| transition(o, INPUT_REST, write))
        .collect();
    let post: Vec<_> = pictures
        .generated
        .iter()
        .map(|o| transition(o, write, INPUT_REST))
        .collect();
    // The input leases and all output slots survive the whole submission.
    unsafe { list.ResourceBarrier(&pre) };
    let result = (1..=count).try_for_each(|k| {
        evaluate_ngx_dlss(
            list,
            feature,
            &pictures,
            inputs,
            view,
            previous,
            count,
            k,
            previous.is_none(),
            false,
            true,
        )
        .map_err(|e| format!("eye {i}, index {k}/{count}: {e}"))
    });
    unsafe { list.ResourceBarrier(&post) };
    result
}

// Alternate advances one independent NGX history every other real frame.
#[derive(Default)]
pub(crate) struct AlternateEye {
    feature: Option<NgxDlssFeature>,
    outputs: Vec<ID3D12Resource>,
    prev: Option<View>,
    logged: bool,
}

impl AlternateEye {
    pub(crate) fn interrupt(&mut self) {
        self.prev = None;
    }

    pub(crate) fn record(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        color: &ID3D12Resource,
        d: &DepthSnapshot,
        count: u32,
        eye: usize,
    ) -> Result<Vec<ID3D12Resource>, String> {
        let desc = unsafe { color.GetDesc() };
        let size = [desc.Width as u32, desc.Height];
        let Some((inputs, view)) = input(d, size) else {
            self.interrupt();
            return Ok(Vec::new());
        };
        let made = Made {
            picture: (size[0], size[1], desc.Format.0),
            render: inputs.render,
            flags: 0,
        };
        if self.feature.is_none() {
            let most = ngx_most_generated()?;
            let unlock = crate::streamline::mfg_unlocker_loaded();
            vr_log(&format!(
                "vr: Alternate DLSS FG eye={eye} request={}x NGX_max={}x unlocker={unlock} output={size:?} render={:?} MV={:?} depth={:?} scale={:?}",
                count + 1, most + 1, made.render, inputs.copies.made_for[1].Format,
                inputs.copies.made_for[0].Format, inputs.vectors_scale
            ));
            if !allowed(count, most, unlock) {
                return Err("unsupported Alternate DLSS FG multiplier".into());
            }
            self.feature = Some(make_ngx_dlss_feature(list, made)
                .ok_or_else(|| format!("NGX create eye {eye}"))?);
        }
        let feature = self.feature.as_ref().unwrap();
        if feature.made_for != made {
            return Err("resolution changed, reselect Alternate output".into());
        }
        while self.outputs.len() < count as usize {
            let mut out = desc;
            out.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
            self.outputs.push(texture(&out, INPUT_REST).ok_or("NGX output allocation")?);
        }
        record_eye(list, feature, color, &self.outputs, made, &inputs, &view,
            self.prev.as_ref(), count, eye)?;
        if self.prev.replace(view).is_none() {
            return Ok(Vec::new());
        }
        if !self.logged {
            vr_log(&format!("vr: Alternate DLSS FG eye={eye} NGX accepted {count} indices with depth + same-eye vectors"));
            self.logged = true;
        }
        Ok(self.outputs.clone())
    }
}

impl Stereo {
    pub(crate) fn interrupt(&mut self) {
        self.prev = None;
    }

    pub(crate) fn record(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        colors: [&ID3D12Resource; 2],
        guides: [&DepthSnapshot; 2],
        count: u32,
    ) -> Result<Vec<[ID3D12Resource; 2]>, String> {
        let desc = unsafe { colors[0].GetDesc() };
        let size = [desc.Width as u32, desc.Height];
        let [Some((li, lv)), Some((ri, rv))] = guides.map(|d| input(d, size)) else {
            return Err("invalid per-eye camera, depth or motion".into());
        };
        let inputs = [li, ri];
        let views = [lv, rv];
        if inputs[0].render != inputs[1].render
            || inputs[0].copies.vectors == inputs[1].copies.vectors
            || inputs[0].copies.depth == inputs[1].copies.depth
            || colors[0] == colors[1]
        {
            return Err("invalid or shared stereo inputs".into());
        }
        let made = Made {
            picture: (size[0], size[1], desc.Format.0),
            render: inputs[0].render,
            flags: 0,
        };
        if !self.checked {
            let most = ngx_most_generated()?;
            let unlock = crate::streamline::mfg_unlocker_loaded();
            vr_log(&format!(
                "vr: Native DLSS FG request={}x NGX_max={}x unlocker={unlock} experimental={} output={size:?} render={:?} MV={:?} depth={:?} scale={:?} eyes={:?}",
                count + 1,
                most + 1,
                count > most,
                made.render,
                inputs[0].copies.made_for[1].Format,
                inputs[0].copies.made_for[0].Format,
                inputs[0].vectors_scale,
                views.map(|v| v.to_world[3])
            ));
            if !allowed(count, most, unlock) {
                return Err("requested multiplier exceeds NGX support without MFG Unlocker".into());
            }
            self.checked = true;
        }
        for i in 0..2 {
            if let Some(f) = &self.features[i] {
                if f.made_for != made {
                    return Err("resolution changed, reselect Native Output".into());
                }
            } else {
                self.features[i] = Some(
                    make_ngx_dlss_feature(list, made)
                        .ok_or_else(|| format!("NGX create eye {i}"))?,
                );
            }
            while self.outputs[i].len() < count as usize {
                let mut out = desc;
                out.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
                self.outputs[i].push(texture(&out, INPUT_REST).ok_or("NGX output allocation")?);
            }
        }
        let [Some(left), Some(right)] = self.features.each_ref().map(Option::as_ref) else {
            unreachable!()
        };
        if left.handle == right.handle {
            return Err("NGX shared eye histories".into());
        }
        for (i, feature) in [left, right].into_iter().enumerate() {
            record_eye(list, feature, colors[i], &self.outputs[i], made,
                &inputs[i], &views[i], self.prev.as_ref().map(|p| &p[i]), count, i)?;
        }
        if self.prev.replace(views).is_none() {
            return Ok(Vec::new());
        }
        if !self.logged {
            vr_log(&format!(
                "vr: Native DLSS FG NGX accepted {count} indices per eye, two histories, depth + same-eye vectors."
            ));
            self.logged = true;
        }
        Ok((0..count as usize)
            .map(|k| [self.outputs[0][k].clone(), self.outputs[1][k].clone()])
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_dlss_count_is_intermediates() {
        assert!(allowed(1, 1, false));
        assert!(!allowed(2, 1, false));
        assert!(allowed(2, 2, false));
        assert!(allowed(3, 1, true));
        assert!(!allowed(4, 3, true));
        assert!(!allowed(0, 1, true));
    }
}
