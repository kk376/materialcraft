//! Native ray-traced viewport. The cook and the window share one wgpu device.
mod geometry;
mod map_texture;
mod path_accumulation;
mod render_error;
mod source;
mod uniform;
mod viewport_frame;

use std::sync::Arc;

use materialcraft_nodes::atomic::MaterialInput;
use wgpu::util::DeviceExt;

use crate::{Lighting, Scene, Settings};
use geometry::Geometry;
use map_texture::MapTexture;
use path_accumulation::PathAccumulation;

pub use render_error::RenderError;
pub use viewport_frame::ViewportFrame;

const CHANNELS: usize = 10;
const WORKGROUP_SIDE: u32 = 8;
const FRAME_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
const PATH_PIXEL_BYTES: u64 = size_of::<[f32; 4]>() as u64;

pub struct GpuViewport {
    device: wgpu::Device,
    queue: wgpu::Queue,
    health: crate::DeviceHealth,
    pipeline: wgpu::ComputePipeline,
    unpack: wgpu::ComputePipeline,
    geometry: Option<Geometry>,
    maps: [Option<MapTexture>; CHANNELS],
    empty: wgpu::TextureView,
    sampler: wgpu::Sampler,
    environment_sampler: wgpu::Sampler,
    environment: Option<(std::sync::Weak<Lighting>, wgpu::TextureView)>,
    frames: [Option<ViewportFrame>; 2],
    /// The path tracer's running sum per pixel (RGB and the ray count) and the frame size it is for
    accumulation: Option<PathAccumulation>,
    /// What binding 19 holds when no path tracer pass runs
    no_accumulation: wgpu::Buffer,
}

impl GpuViewport {
    pub fn available(device: &wgpu::Device, adapter: &wgpu::Adapter) -> bool {
        let info = adapter.get_info();
        let limits = device.limits();
        let backend = info.backend == wgpu::Backend::Vulkan
            || cfg!(windows) && info.backend == wgpu::Backend::Dx12
            || cfg!(target_os = "macos") && info.backend == wgpu::Backend::Metal;
        backend
            && (info.device_type != wgpu::DeviceType::Cpu || std::env::var_os("MATERIALCRAFT_COMPUTE").is_some_and(|mode| mode == "gpu"))
            && !std::env::var_os("MATERIALCRAFT_COMPUTE").is_some_and(|mode| mode == "cpu")
            && adapter.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)
            && limits.max_storage_buffers_per_shader_stage >= 5
            && limits.max_storage_textures_per_shader_stage >= 1
            && limits.max_sampled_textures_per_shader_stage >= (CHANNELS + 1) as u32
            && limits.max_samplers_per_shader_stage >= 2
            && limits.max_compute_invocations_per_workgroup >= WORKGROUP_SIDE * WORKGROUP_SIDE
    }

    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, health: crate::DeviceHealth) -> Self {
        let pipeline = |label, source: &'static str, entry_point| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(source.into()) });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(label),
                layout: None,
                module: &module,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let sampler = |address_mode_v| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                address_mode_u: wgpu::AddressMode::Repeat,
                address_mode_v,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                ..Default::default()
            })
        };
        Self {
            device: device.clone(),
            queue: queue.clone(),
            health,
            pipeline: pipeline(
                "3D material viewport",
                concat!(include_str!("gpu_viewport/rays.wgsl"), include_str!("gpu_viewport/shade.wgsl")),
                "render_viewport",
            ),
            unpack: pipeline("Viewport resident plane to texture", include_str!("gpu_viewport/convert.wgsl"), "unpack_map"),
            geometry: None,
            maps: std::array::from_fn(|_| None),
            empty: map_texture::texture(device, [1; 2], 1).create_view(&Default::default()),
            sampler: sampler(wgpu::AddressMode::Repeat),
            environment_sampler: sampler(wgpu::AddressMode::ClampToEdge),
            environment: None,
            frames: [None, None],
            accumulation: None,
            no_accumulation: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("No path tracer sums"),
                size: 16,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            }),
        }
    }

    /// Features that still need the exact CPU renderer.
    pub fn supports(settings: &Settings) -> bool {
        use materialcraft_geom::view::Shader;
        !settings.wireframe
            && settings.ao_rays == 0
            && settings.key_light == 0.0
            && settings.look.shader != Shader::MeshInfo
            && settings.materials.assigned().all(|look| look.shader != Shader::MeshInfo)
    }

    /// Whether the device can bind one path-tracing sum per pixel for this viewport.
    pub fn supports_path_size(device: &wgpu::Device, size: [u32; 2]) -> bool {
        let limits = device.limits();
        let limit = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
        Self::path_buffer_size(size).is_some_and(|bytes| bytes <= limit)
    }

    fn path_buffer_size([width, height]: [u32; 2]) -> Option<u64> {
        (u64::from(width) * u64::from(height)).checked_mul(PATH_PIXEL_BYTES)
    }

    /// Release the path-tracing sums when the viewport stops showing that render path.
    pub fn clear_path(&mut self) {
        self.accumulation = None;
    }

    /// Uses resident cook buffers directly. Only CPU-generated maps need an upload.
    pub fn render(
        &mut self,
        scene: &Arc<Scene>,
        maps: [Option<MaterialInput<'_>>; CHANNELS],
        light: &Arc<Lighting>,
        settings: &Settings,
        size: [u32; 2],
    ) -> Result<ViewportFrame, RenderError> {
        self.render_with_memory(scene, maps, light, settings, size, || None)
    }

    /// Include the presentation adapter's latest (total, free) byte counts for large map sets.
    pub fn render_with_memory(
        &mut self,
        scene: &Arc<Scene>,
        maps: [Option<MaterialInput<'_>>; CHANNELS],
        light: &Arc<Lighting>,
        settings: &Settings,
        size: [u32; 2],
        memory: impl FnOnce() -> Option<(u64, u64)>,
    ) -> Result<ViewportFrame, RenderError> {
        let limit = self.device.limits().max_texture_dimension_2d;
        if !self.health.is_ok() || !Self::supports(settings) || size.into_iter().any(|side| side == 0 || side > limit) {
            return Err(RenderError::Unsupported);
        }

        let path = settings.path.filter(|_| Self::supports_path_size(&self.device, size));
        let samples = path.map_or(settings.supersample, |pass| pass.sample_count(settings.supersample));
        if path.is_none() || self.accumulation.as_ref().is_some_and(|sum| sum.size != size) {
            self.clear_path();
        }

        let previous_samples = self.accumulation.as_ref().map_or(0, |sum| sum.samples);
        if path.is_some_and(|pass| samples == 0 || (pass.done != 0 && pass.done != previous_samples)) {
            return Err(RenderError::Unsupported);
        }

        let settings = &Settings { path, supersample: samples, ..*settings };
        let frame_slot = self
            .frames
            .iter()
            .position(|f| f.as_ref().is_some_and(|f| f.reusable() && f.size == size))
            .or_else(|| self.frames.iter().position(|f| f.as_ref().is_none_or(ViewportFrame::reusable)))
            .ok_or(RenderError::Timeout)?;

        // Displayed frames own their output, so release obsolete maps before allocating replacements
        for (old, input) in self.maps.iter_mut().zip(maps) {
            if !input.is_some_and(|input| old.as_ref().is_some_and(|map| map.matches(input))) {
                *old = None;
            }
        }

        // Account for every missing channel before queuing the first texture write
        let missing = self.maps.iter().zip(maps).filter_map(|(old, input)| {
            let input = input?;
            old.is_none().then(|| (input.size(), matches!(input, MaterialInput::Host(_))))
        });
        let reserved = || self.device.generate_allocator_report().map(|report| report.total_reserved_bytes);
        if let Err(error) = map_texture::admit(missing, memory, reserved) {
            self.maps.fill_with(|| None);
            return Err(error);
        }

        let mut encoder = self.device.create_command_encoder(&Default::default());
        if self.geometry.as_ref().is_none_or(|geometry| !geometry.matches(scene)) {
            // The displayed frame owns its texture and no longer needs the old geometry
            self.geometry = None;
            self.geometry = Geometry::new(&self.device, scene);
        }

        let geometry = self.geometry.as_ref().ok_or(RenderError::Unsupported)?;
        let mut map_flags = 0;
        let mut converted = std::array::from_fn::<_, CHANNELS, _>(|_| None);
        for (index, input) in maps.iter().copied().enumerate() {
            if let Some(input) = input {
                map_flags |= 1 << index;
                if self.maps[index].is_none() {
                    converted[index] = Some(MapTexture::new(&self.device, &self.queue, &mut encoder, &self.unpack, input).ok_or(RenderError::Unsupported)?);
                }
            }
        }
        let lighting = Arc::downgrade(light);
        if self.environment.as_ref().is_none_or(|(owner, _)| !owner.ptr_eq(&lighting)) {
            self.environment = None;
            let first = light.specular.first().ok_or(RenderError::Unsupported)?;
            let texture = map_texture::texture(&self.device, [first.width, first.height], light.specular.len() as u32);
            for (mip, level) in light.specular.iter().enumerate() {
                let pixels: Vec<u16> = level.data.iter().flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 1.0].map(map_texture::half)).collect();
                map_texture::upload(&self.queue, &texture, mip as u32, 0, [level.width, level.height], &pixels);
            }
            self.environment = Some((lighting, texture.create_view(&Default::default())));
        }
        let (_, environment) = self.environment.as_ref().ok_or(RenderError::Unsupported)?;
        if settings.path.is_some() && self.accumulation.is_none() {
            let bytes = Self::path_buffer_size(size).ok_or(RenderError::Unsupported)?;
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Path tracer sums"),
                size: bytes,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            });
            self.accumulation = Some(PathAccumulation { buffer, size, samples: 0 });
        }
        let uniforms = uniform::make(scene, light, settings, size, map_flags, geometry.node_count);
        let params = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Viewport camera and material"),
            contents: bytemuck::cast_slice(&uniforms),
            usage: wgpu::BufferUsages::UNIFORM,
        });

        // Binding 18, after the maps: each material's look and the material of each mesh part
        let material_rows = uniform::materials(settings, map_flags);
        let materials = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Viewport materials"),
            contents: bytemuck::cast_slice(&material_rows),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let frame = self.frames[frame_slot].get_or_insert_with(|| ViewportFrame::new(&self.device, &self.queue, &self.health, size));
        if frame.size != size {
            *frame = ViewportFrame::new(&self.device, &self.queue, &self.health, size);
        }
        let bindings = [
            params.as_entire_binding(),
            geometry.nodes.as_entire_binding(),
            geometry.vertices.as_entire_binding(),
            geometry.triangles.as_entire_binding(),
            wgpu::BindingResource::TextureView(&frame.view),
            wgpu::BindingResource::Sampler(&self.sampler),
            wgpu::BindingResource::Sampler(&self.environment_sampler),
            wgpu::BindingResource::TextureView(environment),
        ];
        let entries: Vec<_> = bindings
            .into_iter()
            .chain(converted.iter().zip(&self.maps).map(|(new, old)| {
                let selected = new.as_ref().or(old.as_ref());
                wgpu::BindingResource::TextureView(selected.map_or(&self.empty, |map| &map.view))
            }))
            .chain(std::iter::once(materials.as_entire_binding()))
            .chain(std::iter::once(self.accumulation.as_ref().map_or(&self.no_accumulation, |sum| &sum.buffer).as_entire_binding()))
            .enumerate()
            .map(|(index, resource)| wgpu::BindGroupEntry { binding: index as u32, resource })
            .collect();
        let binding = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("3D viewport inputs"),
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &entries,
        });
        {
            let mut compute = encoder.begin_compute_pass(&Default::default());
            compute.set_pipeline(&self.pipeline);
            compute.set_bind_group(0, &binding, &[]);
            compute.dispatch_workgroups(size[0].div_ceil(WORKGROUP_SIDE), size[1].div_ceil(WORKGROUP_SIDE), 1);
        }
        let submission = self.queue.submit([encoder.finish()]);

        // Wait on the worker before publishing or reusing writable textures
        if !crate::gpu_wait::wait(&self.health, &self.device, submission, FRAME_WAIT, || false) {
            self.accumulation = None;
            return Err(if self.health.is_ok() { RenderError::Timeout } else { RenderError::Unsupported });
        }

        if let (Some(pass), Some(sum)) = (path, self.accumulation.as_mut()) {
            sum.samples = pass.done + samples;
        }

        for (new, old) in converted.into_iter().zip(&mut self.maps) {
            if new.is_some() {
                *old = new;
            }
        }
        Ok(frame.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_gpu_device::{Preference, Request};
    use craft_texture::{Image, Kind};

    #[test]
    fn viewport_shades_the_maps_and_keeps_a_displayed_frame_unchanged() {
        let _adapter_test = crate::NATIVE_ADAPTER_TEST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Ok(instance) = craft_gpu_device::native_instance() else { return };
        let Ok(device) = craft_gpu_device::open(&instance, None, &Preference::Auto, &Request::default()) else { return };
        if !device.adapter.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS) {
            return;
        }

        let mut gpu = GpuViewport::new(&device.device, &device.queue, device.health.clone());
        let scene = Arc::new(Scene::builtin("sphere"));
        let light = Arc::new(Lighting::new("studio"));
        let red = Image::filled(16, 16, Kind::Color, [0.8, 0.1, 0.1, 1.0]);
        let blue = Image::filled(16, 16, Kind::Color, [0.1, 0.1, 0.8, 1.0]);
        let mut maps = [None; CHANNELS];
        let settings = Settings::default();
        maps[0] = Some(MaterialInput::Host(&red));
        let first = gpu.render(&scene, maps, &light, &settings, [64, 64]).unwrap();
        maps[0] = Some(MaterialInput::Host(&blue));
        let second = gpu.render(&scene, maps, &light, &settings, [64, 64]).unwrap();
        let first = first.read_rgba8().unwrap();
        let second = second.read_rgba8().unwrap();
        let center = (32 * 64 + 32) * 4;
        assert!(first[center] > first[center + 2], "the old displayed frame was overwritten");
        assert!(second[center + 2] > second[center], "the new material did not reach the viewport");
        let cpu = crate::render(&scene, &crate::Maps { base_color: Some(red), ..Default::default() }, &light, &settings, 64, 64);
        assert!(first[center..center + 3].iter().zip(&cpu[center..center + 3]).all(|(gpu, cpu)| gpu.abs_diff(*cpu) <= 8));
    }

    #[test]
    fn viewport_finds_the_nearest_surface_where_parts_hide_each_other() {
        let _adapter_test = crate::NATIVE_ADAPTER_TEST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Ok(instance) = craft_gpu_device::native_instance() else { return };
        let Ok(device) = craft_gpu_device::open(&instance, None, &Preference::Auto, &Request::default()) else { return };
        if !device.adapter.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS) {
            return;
        }

        // The handle and lid occlude differently shaded faces of the crate from above
        let mut gpu = GpuViewport::new(&device.device, &device.queue, device.health.clone());
        let scene = Arc::new(Scene::builtin("crate"));
        let light = Arc::new(Lighting::new("studio"));
        let view = materialcraft_geom::view::View3d { pitch: 35.0, shader: materialcraft_geom::view::Shader::Lambert, ..Default::default() };
        let settings = Settings::for_view(&view);
        if !GpuViewport::supports(&settings) {
            return;
        }

        let side = 96;
        let shown = gpu.render(&scene, [None; CHANNELS], &light, &settings, [side, side]).unwrap().read_rgba8().unwrap();
        let cpu = crate::render(&scene, &crate::Maps::default(), &light, &settings, side, side);

        let differing = shown.chunks(4).zip(cpu.chunks(4)).filter(|(gpu, cpu)| gpu[..3].iter().zip(&cpu[..3]).any(|(g, c)| g.abs_diff(*c) > 8)).count();

        // Edge pixels may round either way
        assert!(differing * 100 < 3 * (side * side) as usize, "{differing} pixels show another surface than on the CPU");
    }

    #[test]
    fn viewport_uses_the_painted_materials_height_switch() {
        use materialcraft_geom::view::{HeightTechnique, SceneMaterial, View3d};

        let _adapter_test = crate::NATIVE_ADAPTER_TEST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let device = craft_gpu_device::native_instance().and_then(|instance| craft_gpu_device::open(&instance, None, &Preference::Auto, &Request::default()));
        let Ok(device) = device else {
            assert!(std::env::var_os("MC_VIEWPORT_GPU_REQUIRED").is_none(), "a compute adapter is required: {device:?}");
            return;
        };

        if !device.adapter.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS) {
            assert!(std::env::var_os("MC_VIEWPORT_GPU_REQUIRED").is_none(), "the adapter cannot run compute shaders");
            return;
        }

        let mut gpu = GpuViewport::new(&device.device, &device.queue, device.health.clone());
        let scene = Arc::new(Scene::builtin("cube"));
        let light = Arc::new(Lighting::new("studio"));
        let stripes = Image::gray(16, 16, |x, _| (x % 2) as f32);
        let height = Image::filled(16, 16, Kind::Gray, [1.0; 4]);
        let mut maps = [None; CHANNELS];
        maps[0] = Some(MaterialInput::Host(&stripes));
        maps[7] = Some(MaterialInput::Host(&height));
        let mut view = View3d { technique: HeightTechnique::Parallax, height_scale: 0.2, ..View3d::default() };
        view.materials.push(SceneMaterial { parts: scene.mesh.materials.clone(), ..Default::default() });
        let mut draw = |view: &View3d| {
            let settings = Settings { materials: crate::MeshMaterials::of(view, &scene.mesh), ..Settings::for_view(view) };
            gpu.render(&scene, maps, &light, &settings, [32, 32]).unwrap().read_rgba8().unwrap()
        };

        let raised = draw(&view);
        view.materials[0].disabled.insert("height".into());
        let flat = draw(&view);
        view.disabled.insert("height".into());
        let both_flat = draw(&view);

        assert!(raised != flat, "the assigned material's height switch must affect its texture");
        assert!(flat == both_flat, "the unassigned default must not shift the texture");
    }

    #[test]
    fn viewport_path_passes_stop_at_the_target_sample_count() {
        let _adapter_test = crate::NATIVE_ADAPTER_TEST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let device = craft_gpu_device::native_instance().and_then(|instance| craft_gpu_device::open(&instance, None, &Preference::Auto, &Request::default()));
        let Ok(device) = device else {
            assert!(std::env::var_os("MC_VIEWPORT_GPU_REQUIRED").is_none(), "the GPU viewport test requires a native compute adapter: {device:?}");
            eprintln!("skipping GPU viewport path passes: no native adapter");
            return;
        };

        if !device.adapter.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS) {
            assert!(std::env::var_os("MC_VIEWPORT_GPU_REQUIRED").is_none(), "the selected adapter cannot run compute shaders");
            eprintln!("skipping GPU viewport path passes: the selected adapter cannot run compute shaders");
            return;
        }

        let mut gpu = GpuViewport::new(&device.device, &device.queue, device.health.clone());
        let scene = Arc::new(Scene::builtin("sphere"));
        let light = Arc::new(Lighting::new("studio"));
        let size = [29, 23];
        let target = 11;
        let batch = 8;
        let mut path = crate::PathPass { done: 0, target, reflections: 0.0, roughness: 0.0 };
        let mut settings = Settings { supersample: target, path: Some(path), ..Settings::default() };

        let single = gpu.render(&scene, [None; CHANNELS], &light, &settings, size).unwrap().read_rgba8().unwrap();
        settings.supersample = batch;
        gpu.render(&scene, [None; CHANNELS], &light, &settings, size).unwrap();
        path.done = batch;
        settings.path = Some(path);
        let split = gpu.render(&scene, [None; CHANNELS], &light, &settings, size).unwrap().read_rgba8().unwrap();

        assert!(single.iter().zip(&split).all(|(single, split)| single.abs_diff(*split) <= 1), "the last pass added rays beyond the target");
    }

    #[test]
    fn switching_to_a_ray_traced_frame_releases_the_path_sums() {
        let _adapter_test = crate::NATIVE_ADAPTER_TEST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let device = craft_gpu_device::native_instance().and_then(|instance| craft_gpu_device::open(&instance, None, &Preference::Auto, &Request::default()));
        let Ok(device) = device else {
            assert!(std::env::var_os("MC_VIEWPORT_GPU_REQUIRED").is_none(), "the GPU viewport test requires a native compute adapter: {device:?}");
            eprintln!("skipping path-sum lifetime test: no native adapter");
            return;
        };

        if !device.adapter.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS) {
            assert!(std::env::var_os("MC_VIEWPORT_GPU_REQUIRED").is_none(), "the selected adapter cannot run compute shaders");
            eprintln!("skipping path-sum lifetime test: the selected adapter cannot run compute shaders");
            return;
        }

        let mut gpu = GpuViewport::new(&device.device, &device.queue, device.health.clone());
        let light = Arc::new(Lighting::new("studio"));
        let path = crate::PathPass { done: 0, target: 4, reflections: 0.0, roughness: 0.0 };
        let ray = Settings { supersample: 1, ..Settings::default() };
        let settings = Settings { path: Some(path), ..ray };
        let report = || {
            device.device.generate_allocator_report().map(|report| {
                report.allocations.into_iter().filter(|allocation| allocation.name == "Path tracer sums").map(|allocation| allocation.size).collect::<Vec<_>>()
            })
        };

        for (name, size) in [("plane", [256, 160]), ("sphere", [386, 214])] {
            let scene = Arc::new(Scene::builtin(name));
            let frame = gpu.render(&scene, [None; CHANNELS], &light, &settings, size).unwrap();
            let allocated = gpu.accumulation.as_ref().unwrap().buffer.size();
            let live = report();

            gpu.render(&scene, [None; CHANNELS], &light, &ray, size).unwrap();
            let after = report();

            assert!(gpu.accumulation.is_none(), "the ray tracer retained the path sums");
            assert_eq!(frame.size, size, "the previous displayed frame remains usable");
            if let (Some(live), Some(after)) = (&live, &after) {
                assert_eq!(live.len(), 1, "exactly one accumulator should be live");
                assert!(after.is_empty(), "the accumulator still has a device allocation: {after:?}");
            }
            eprintln!("{name} {size:?}: path buffer {allocated} bytes, device allocation with path {live:?}, after ray frame {after:?}");
        }
    }
}
