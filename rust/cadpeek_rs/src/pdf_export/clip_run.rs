//! One clip chain per run of primitives that share it (#1001).
//!
//! A clip path is graphics state (ISO 32000-2 §8.5.4): it holds until the `Q` that restores it.
//! Pushing the chain again for every primitive repeats every vertex of a curved viewport or XCLIP
//! boundary once per object it clips, so the page grew with objects × boundary vertices: a
//! circular viewport over 36,095 true-colour SOLIDs ran out of time and memory. A layer run is a
//! marked-content sequence, which nests inside `q`…`Q` (§14.6), so it closes before the clip
//! changes and reopens inside the new chain.
use super::PdfEmitter;

#[cfg(test)]
mod tests;

/// The clip chain held open on the surface for a run of consecutive primitives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ClipRun {
    /// The `clip_id` every primitive of the run shares (`None`: unclipped).
    id: Option<u32>,
    /// How many clip paths of that chain are pushed, each to be popped once.
    depth: usize,
}

impl PdfEmitter<'_, '_> {
    /// Opens the clip chain of `clip_id` unless the previous primitive left that same chain open.
    pub(super) fn enter_clip_run(&mut self, clip_id: Option<u32>) {
        if self.clip_run.id == clip_id {
            return;
        }
        self.close_ocg_layer();
        self.leave_clip_run();
        let depth = self.push_clip_chain(clip_id);
        self.clip_run = ClipRun { id: clip_id, depth };
    }

    /// Restores the graphics state saved by [`Self::enter_clip_run`]; the surface is then unclipped.
    pub(super) fn leave_clip_run(&mut self) {
        let run = std::mem::take(&mut self.clip_run);
        self.pop_clips(run.depth);
    }
}
