use std::sync::Arc;

use materialcraft_engine::{eval::NodeOutput, nodes::atomic::BlurExecutor};
use materialcraft_render::{Lighting, Settings};

use super::frame_scene::FrameScene;

pub(super) struct ViewportJob {
    pub key: u64,
    pub full: bool,
    pub area: (u32, u32),
    pub content: u64,
    /// The path tracer's rays per pixel once this pass is summed; `None` for a whole frame
    pub summed: Option<u32>,
    pub pixels: [u32; 2],
    pub scene: FrameScene,
    pub light: Arc<Lighting>,
    pub settings: Settings,
    pub maps: [Option<NodeOutput>; 10],
    pub executor: Option<Arc<dyn BlurExecutor>>,
}
