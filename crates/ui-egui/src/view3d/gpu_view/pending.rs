use std::sync::mpsc::Receiver;

use super::finished::Finished;

pub(super) struct Pending {
    pub(super) key: u64,
    pub(super) full: bool,
    pub(super) area: (u32, u32),
    pub(super) content: u64,
    /// The path tracer's rays per pixel once this pass is summed
    pub(super) summed: Option<u32>,
    pub(super) result: Receiver<Finished>,
}
