use materialcraft_geom::view::{Background, ColorSpace, DiagnosticMode, Shader, View3d, ViewChannels};

use crate::{Lighting, Look, MATERIAL_GROUPS, Scene, Settings, camera};

// Parameter rows shared with the viewport ray and shading shaders
const SETTINGS_ROWS: usize = 41;

pub(super) fn make(scene: &Scene, light: &Lighting, s: &Settings, [w, h]: [u32; 2], maps: u32, nodes: u32) -> [[f32; 4]; SETTINGS_ROWS] {
    let mut p = [[0.0; 4]; SETTINGS_ROWS];
    let cam = camera(scene, s);
    p[..4].copy_from_slice(&cam.view_proj(w as f32 / h as f32).inverse().to_cols_array_2d());
    p[4] = cam.eye().extend(2f32.powf(s.exposure)).to_array();
    p[5] = cam.forward().extend(scene.radius).to_array();
    let [near, far] = s.clip.unwrap_or([0.0, f32::MAX]);
    p[6] = [s.tiling * s.uv_scale[0], s.tiling * s.uv_scale[1], near, far];
    let aces = s.color_space == ColorSpace::Aces;
    let flags = [s.alpha_view, s.backface_culling, s.transparency, s.ortho, s.clip.is_some(), aces, s.env_light]
        .into_iter()
        .enumerate()
        .fold(0, |flags, (index, flag)| flags | (u32::from(flag) << index));
    p[7] = [w as f32, h as f32, s.supersample.clamp(1, crate::preview::MAX_SUPERSAMPLE) as f32, flags as f32];
    let look = &s.look;
    p[8] = look.base_color.extend(look.base_weight).to_array();
    p[9] = [look.roughness, look.metalness, look.opacity, look.ambient_occlusion];
    p[10] = look.normal.extend((maps & used_maps(look)) as f32).to_array();
    p[11] = look.specular_color.extend(look.specular_weight).to_array();
    p[12] = look.emission_color.extend(look.emission_luminance).to_array();
    let (sin, cos) = (-s.env_rotation).to_radians().sin_cos();
    p[13] = [sin, cos, look.ior, look.diffuse_roughness];
    p[14] = [s.ambient[0], s.ambient[1], s.ambient[2], look.glossiness];
    let background = match s.background {
        Background::Studio => 0.0,
        Background::Color => 1.0,
        Background::Environment => 2.0,
    };

    // Numeric diagnostics bypass display encoding
    let data = s.diagnostic.shows_data();
    let model = model(look, s);
    let lit = !s.alpha_view && !data && model != 1.0;
    let background_color = s.background_color.map(|x| {
        if lit && aces {
            inverse_aces(x)
        } else if s.alpha_view || data {
            craft_texture::linear_to_srgb(x)
        } else {
            x
        }
    });
    p[15] = [background_color[0], background_color[1], background_color[2], background];
    let studio = crate::preview::BACKDROP_DISPLAY.map(|x| if aces { inverse_aces(x) } else { x });
    let channels = match s.channels {
        ViewChannels::Rgb => 0.0,
        ViewChannels::Red => 1.0,
        ViewChannels::Green => 2.0,
        ViewChannels::Blue => 3.0,
    };
    p[16] = [studio[0], studio[1], channels, model];
    for (row, value) in p[17..26].iter_mut().zip(light.sh) {
        *row = [value[0], value[1], value[2], 0.0];
    }

    // The shader recognizes raw data by this offset in the first irradiance row
    const RAW_DIAGNOSTIC_OFFSET: u32 = 100;
    p[17][3] = (s.diagnostic.index() + if data { RAW_DIAGNOSTIC_OFFSET } else { 0 }) as f32;

    // Unused irradiance components carry the path budget and ground reflection settings
    if let Some(pass) = s.path {
        p[18][3] = 1.0;
        p[19][3] = pass.done as f32;
        p[20][3] = pass.target.max(1) as f32;
        p[21][3] = pass.reflections.clamp(0.0, 1.0);
        p[22][3] = pass.roughness.clamp(0.0, 1.0);
    }
    for (index, lamp) in s.lights.iter().enumerate() {
        if let Some(lamp) = lamp {
            let position = scene.center + materialcraft_geom::glam::Vec3::from(lamp.position) * scene.radius;
            p[26 + index * 2] = position.extend(1.0).to_array();
            p[27 + index * 2] = [lamp.color[0], lamp.color[1], lamp.color[2], 0.0];
        }
    }
    p[30] = look.glossy_specular.extend(if s.normal_y_flip { -1.0 } else { 1.0 }).to_array();
    p[31] = [s.relief.depth * 0.5, s.relief.level, nodes as f32, light.specular.len().saturating_sub(1) as f32];
    p[32] = look.subsurface_color.extend(look.subsurface_weight).to_array();
    p[33] = look.subsurface_tint.extend(look.anisotropy).to_array();
    p[34] = look.fuzz_color.extend(look.fuzz_weight).to_array();
    p[35] = look.coat_color.extend(look.coat_weight).to_array();
    p[36] = [look.coat_ior, look.coat_roughness, look.coat_darkening, look.fuzz_roughness];
    p[37] = look.transmission_color.extend(look.transmission_weight).to_array();
    if let Some(ground) = s.ground.filter(|_| lit) {
        p[39] = [1.0, scene.floor + ground.height, ground.shadow_intensity.clamp(0.0, 1.0), scene.center.x];
        p[40] = [scene.center.z, crate::preview::GROUND_ALBEDO, 0.0, 0.0];
    }
    if s.shadows {
        p[40][2] = s.shadow_samples.clamp(1, View3d::MAX_SHADOW_SAMPLES) as f32;
        p[40][3] = s.shadow_opacity.clamp(0.0, 1.0);
    }
    p[38] = [look.thin_film_weight, look.thin_film_thickness, look.thin_film_ior, s.ao_opacity.clamp(0.0, 1.0)];
    p
}

/// Rows per material in the viewport's material buffer; must match LOOK_ROWS in rays.wgsl
pub(super) const LOOK_ROWS: usize = 14;

/// The map channels `look` reads, one bit each in the viewport's binding order.
fn used_maps(look: &Look) -> u32 {
    [
        look.base_color_map,
        look.normal_map,
        look.roughness_map,
        look.metalness_map,
        look.ambient_occlusion_map,
        look.emission_map,
        look.opacity_map,
        look.parallax,
        look.scattering_map,
        look.scattering_color_map,
    ]
    .into_iter()
    .enumerate()
    .fold(0, |f, (i, flag)| f | (u32::from(flag) << i))
}

/// The shading model the shader reads: 0 physical, 1 unlit (also a diagnostic mode that shows colors), 2 Lambert,
/// 3 Blinn, 4 specular-glossiness
fn model(look: &Look, s: &Settings) -> f32 {
    match look.shader {
        _ if s.diagnostic != DiagnosticMode::None && !s.diagnostic.shows_data() => 1.0,
        Shader::Unlit => 1.0,
        Shader::Lambert => 2.0,
        Shader::Blinn => 3.0,
        Shader::SpecularGlossiness => 4.0,
        _ => 0.0,
    }
}

/// One material's rows, the uniform rows the shader once read for it: 8, 9, 10, 11, 12, then [13.z, 13.w, 14.w, 16.w],
/// then 30, 32 to 37 and 38
fn look_rows(look: &Look, s: &Settings, maps: u32) -> [[f32; 4]; LOOK_ROWS] {
    [
        look.base_color.extend(look.base_weight).to_array(),
        [look.roughness, look.metalness, look.opacity, look.ambient_occlusion],
        look.normal.extend((maps & used_maps(look)) as f32).to_array(),
        look.specular_color.extend(look.specular_weight).to_array(),
        look.emission_color.extend(look.emission_luminance).to_array(),
        [look.ior, look.diffuse_roughness, look.glossiness, model(look, s)],
        look.glossy_specular.extend(if s.normal_y_flip { -1.0 } else { 1.0 }).to_array(),
        look.subsurface_color.extend(look.subsurface_weight).to_array(),
        look.subsurface_tint.extend(look.anisotropy).to_array(),
        look.fuzz_color.extend(look.fuzz_weight).to_array(),
        look.coat_color.extend(look.coat_weight).to_array(),
        [look.coat_ior, look.coat_roughness, look.coat_darkening, look.fuzz_roughness],
        look.transmission_color.extend(look.transmission_weight).to_array(),
        [look.thin_film_weight, look.thin_film_thickness, look.thin_film_ior, s.ao_opacity.clamp(0.0, 1.0)],
    ]
}

/// The header stores the slot count, first table row and group count. The default
/// look precedes the added looks and the optional four-groups-per-row table.
pub(super) fn materials(s: &Settings, maps: u32) -> Vec<[f32; 4]> {
    let slots = 1 + s.materials.added().count();
    let groups = if slots == 1 { 0 } else { MATERIAL_GROUPS };
    let table = 1 + slots * LOOK_ROWS;
    let mut rows = Vec::with_capacity(table + groups / 4);
    rows.push([slots as f32, table as f32, groups as f32, 0.0]);

    for look in std::iter::once(&s.look).chain(s.materials.added()) {
        rows.extend(look_rows(look, s, maps));
    }
    rows.extend((0..groups / 4).map(|row| std::array::from_fn::<f32, 4, _>(|cell| s.materials.slot(row * 4 + cell) as f32)));

    rows
}

fn inverse_aces(display: f32) -> f32 {
    crate::preview::inverse_tone_map(ColorSpace::Aces, display)
}
