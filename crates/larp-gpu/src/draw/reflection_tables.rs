//! Bind a GPU-selected private t252 only for this resolve. Leave all
//! standing table contents and their offsets alone, even on failure.
use super::*;
use crate::descriptor::host::HostHeap;
use crate::xr::reflections::{self as rt, Kind};
use anyhow::{Context, Result, ensure};

impl State {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn reflection_tables(
        &mut self,
        kind: Kind,
        list: &HostList,
        pipeline: &HostPipeline,
        host: &HostHeap,
        key: usize,
        starts: &[Placed],
        words: &[u32],
        made: &mut Vec<(u8, u32)>,
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        let sample = rt::camera(kind)?;
        let failed = |error| {
            rt::failed(kind, sample.eye, error);
            None
        };
        let stage = &pipeline.stages[0];
        let Some((param, 12..)) = stage.user_data else {
            return failed(anyhow::anyhow!("unknown user-data layout"));
        };
        let read = || -> Result<_> {
            let table = |index| {
                stage
                    .translated()
                    .host
                    .user_data
                    .iter()
                    .find(|u| u.index == index && u.root == RootType::Table)
                    .map(|u| u.slot)
                    .context("missing table root")
            };
            let slots = [table(4)?, table(5)?];
            ensure!(
                starts.len() == 2,
                "unexpected reflection list count {}",
                starts.len()
            );
            ensure!(slots[0] != slots[1], "duplicate table");
            let tables = slots.map(|slot| starts.iter().position(|p| p.slot == slot));
            let (Some(a), Some(b)) = (tables[0], tables[1]) else {
                anyhow::bail!("missing reflection bindings");
            };
            let ids = [a, b];
            let word = |which: usize, index: usize| -> Option<u32> {
                let t = &starts[ids[which]];
                if index >= t.len {
                    return None;
                }
                let word = match t.source {
                    Source::Table(at) => self.built_ref(true, at).words.get(index),
                    Source::Own(begin) => words.get(begin + index),
                };
                word.copied()
            };
            let view = |which: usize, index: usize| -> Option<View> {
                let &Root::Table(base) = self.roots_ref(true).get(usize::from(slots[which]))?
                else {
                    return None;
                };
                word(which, index)?;
                crate::descriptor::view(base.checked_add(index as u64 * 32)?)
            };
            let inputs = rt::Inputs::read(kind, host.title_null(), word, view)?;
            Ok((slots, inputs, rt::Tables::read(kind, word)?))
        };
        let (slots, inputs, tables) = match read() {
            Ok(data) => data,
            Err(error) => return failed(error),
        };
        let second = tables.second_base();
        let job = rt::Job {
            list,
            pipeline,
            host,
            param,
            sample,
            inputs,
            tables,
        };
        let view = match rt::record(kind, job, || self.single(key, host)) {
            Ok(view) => view,
            Err(error) => return failed(error),
        };
        // The prepass used the same root signature. The original bind
        // uploads all of its constants immediately after table_lists().
        self.sent.forget(true, param);
        made.extend([(slots[0], 0), (slots[1], second)]);
        Some(view)
    }
}
