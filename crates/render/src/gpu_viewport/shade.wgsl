struct Shaded { color: vec3<f32>, opacity: f32, through: vec3<f32> }
struct Surface {
    n: vec3<f32>, v: vec3<f32>, bitangent: vec3<f32>, point: vec3<f32>, face: vec3<f32>,
    base: vec3<f32>, roughness: f32, metalness: f32, ao: f32,
    scattering: f32, scattering_color: vec3<f32>,
}

fn env_direction(d: vec3<f32>) -> vec3<f32> {
    let sin_y = p[13].x;
    let cos_y = p[13].y;
    return vec3(d.x * cos_y + d.z * sin_y, d.y, -d.x * sin_y + d.z * cos_y);
}

fn environment(d: vec3<f32>, rough: f32) -> vec3<f32> {
    let direction = env_direction(d);
    let uv = vec2(atan2(direction.z, direction.x) / (2.0 * PI), acos(clamp(direction.y, -1.0, 1.0)) / PI);
    return textureSampleLevel(env_map, env_sampler, uv, rough * p[31].w).rgb;
}

fn irradiance(normal: vec3<f32>) -> vec3<f32> {
    let n = env_direction(normal);
    let x = n.x;
    let y = n.y;
    let z = n.z;
    let basis = array(0.282095, 0.488603 * y, 0.488603 * z, 0.488603 * x, 1.092548 * x * y, 1.092548 * y * z,
        0.315392 * (3.0 * z * z - 1.0), 1.092548 * x * z, 0.546274 * (x * x - y * y));
    var color = vec3(0.0);
    for (var i = 0u; i < 9u; i++) { color += p[17u + i].rgb * basis[i]; }
    return max(vec3(0.0), color);
}

fn reflectance(ior: f32) -> f32 {
    let i = max(ior, 1.0);
    let r = (i - 1.0) / (i + 1.0);
    return r * r;
}

fn fifth(x: f32) -> f32 { let x2 = x * x; return x2 * x2 * x; }

fn direct(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, diffuse: vec3<f32>, f0: vec3<f32>, rough: f32) -> vec3<f32> {
    let ndl = dot(n, l);
    if (ndl <= 0.0) { return vec3(0.0); }
    let ndv = max(dot(n, v), 1e-4);
    let midway = norm(v + l);
    let ndh = max(dot(n, midway), 0.0);
    let vdh = max(dot(v, midway), 0.0);
    let a2 = max(rough * rough * rough * rough, 1e-4);
    let denom = ndh * ndh * (a2 - 1.0) + 1.0;
    let d = a2 / (PI * denom * denom);
    let k = (rough + 1.0) * (rough + 1.0) / 8.0;
    let g = ndl / (ndl * (1.0 - k) + k) * ndv / (ndv * (1.0 - k) + k);
    let f = f0 + (1.0 - f0) * fifth(1.0 - vdh);
    return ((1.0 - f) * diffuse / PI + f * (d * g / (4.0 * ndv * ndl))) * ndl;
}

fn arrived(surface: Surface, index: u32) -> vec3<f32> {
    let light = p[26u + index * 2u];
    let direction = norm(light.xyz - surface.point);
    if (light.w == 0.0 || dot(surface.face, direction) <= 0.0) { return vec3(0.0); }
    return direction;
}

/// The point light's color as much of it reaches the surface: a shadow takes the shadow opacity's share away
fn reaching(surface: Surface, index: u32) -> vec3<f32> {
    let light = p[26u + index * 2u];
    let color = p[27u + index * 2u].rgb;
    if (light.w == 0.0 || dot(surface.face, light.xyz - surface.point) <= 0.0) { return color; }
    return color * (1.0 - p[40].w * (1.0 - light_open(surface.point, surface.face, light.xyz)));
}

fn classic(surface: Surface) -> vec3<f32> {
    let s = surface;
    let highlights = q[5].w == 3.0;
    let env = select(0.0, 1.0, flag(6u));
    let gloss = q[5].z;

    // The path tracer samples the light from around the surface, bounced light included
    var around = irradiance(s.n) * env;
    if (path_mode()) { around = bounce(s.point, s.face, s.n); }
    var color = (around + p[14].rgb) * s.base * s.ao;
    if (highlights && flag(6u)) {
        color += environment(reflect(-s.v, s.n), 1.0 - gloss) * q[6].rgb * s.ao;
    }
    for (var index = 0u; index < 2u; index++) {
        let direction = arrived(s, index);
        let light = reaching(s, index);
        let facing = max(dot(s.n, direction), 0.0);
        color += s.base * light * facing / PI;
        if (highlights) { color += q[6].rgb * light * pow(max(dot(s.n, norm(s.v + direction)), 0.0), 2.0 + gloss * gloss * 256.0) * facing; }
    }
    return color;
}

fn physical(s: Surface) -> vec3<f32> {
    let ndv = clamp(dot(s.n, s.v), 1e-4, 1.0);
    let metallic = s.metalness;
    let rough = s.roughness;
    let glossy = q[5].w == 4.0;
    var f0 = select(mix(reflectance(q[5].x) * q[3].rgb * q[3].w, s.base * q[3].w, metallic), q[6].rgb, glossy);
    if (q[13].x > 0.0) {
        let ior = max(q[13].z, 1.0);
        let inside = sqrt(max(1.0 - (1.0 - ndv * ndv) / (ior * ior), 0.0));
        let path = (2.0 * ior * max(q[13].y, 0.0) * inside) * 2.0 * PI;
        f0 *= mix(vec3(1.0), 1.0 + cos(path / vec3(0.65, 0.53, 0.46)), q[13].x);
    }
    let transmitted = q[12].w * (1.0 - metallic);
    let scattering = mix(s.base, s.scattering_color, s.scattering);
    let flattening = 1.0 + q[5].y * (0.5 * (1.0 - ndv) - 0.25);
    let diffuse = scattering * (1.0 - metallic) * (1.0 - transmitted) * flattening * select(1.0, 1.0 - max_channel(f0), glossy);
    var color = p[14].rgb * diffuse * s.ao;
    if (flag(6u)) {
        let across = cross(cross(s.bitangent, s.v), s.bitangent);
        let bent = norm(mix(s.n, across, q[8].w * min(rough * 5.0, 1.0)));
        let mirror = reflect(-s.v, bent);
        let r = rough * vec4(-1.0, -0.0275, -0.572, 0.022) + vec4(1.0, 0.0425, 1.04, -0.04);
        let a004 = min(r.x * r.x, exp2(-9.28 * ndv)) * r.x + r.y;
        let scale_bias = vec2(-1.04, 1.04) * a004 + r.zw;
        let specular = environment(mirror, rough) * (f0 * scale_bias.x + scale_bias.y * select(max(q[3].w, metallic), 1.0, glossy));
        let ambient = irradiance(s.n);

        // The path tracer samples the diffuse light instead, bounced light included (below)
        var diffuse_light = ambient;
        if (path_mode()) { diffuse_light = vec3(0.0); }
        color += (diffuse_light * diffuse + specular) * s.ao;
        if (s.scattering > 0.0) {
            color += irradiance(-s.n) * s.scattering_color * q[8].rgb * s.scattering * 0.35 * (1.0 - metallic) * s.ao;
        }
        if (q[9].w > 0.0) {
            let edge = pow(1.0 - ndv, 1.0 + 4.0 * (1.0 - q[11].w));
            color += ambient * q[9].rgb * q[9].w * edge * s.ao;
        }
    }
    if (path_mode()) { color += bounce(s.point, s.face, s.n) * diffuse * s.ao; }
    let lights = array(reaching(s, 0u), reaching(s, 1u));
    for (var index = 0u; index < 2u; index++) {
        color += direct(s.n, s.v, arrived(s, index), diffuse, f0, rough) * lights[index];
    }
    let coat = q[10].w;
    if (coat > 0.0) {
        let coat_f0 = reflectance(q[11].x);
        let fresnel = (coat_f0 + (1.0 - coat_f0) * fifth(1.0 - ndv)) * coat;
        let coat_rough = clamp(q[11].y, 0.02, 1.0);
        color *= mix(vec3(1.0), q[10].rgb, coat) * (1.0 - fresnel) * (1.0 - 0.18 * coat * q[11].z);
        if (flag(6u)) { color += environment(reflect(-s.v, s.face), coat_rough) * fresnel * s.ao; }
        for (var index = 0u; index < 2u; index++) {
            color += direct(s.face, s.v, arrived(s, index), vec3(0.0), vec3(coat_f0), coat_rough) * lights[index] * coat;
        }
    }
    return color;
}

fn parallax(uv: vec2<f32>, view: vec3<f32>) -> vec2<f32> {
    if (p[31].x <= 0.0 || view.z <= 1e-3) { return uv; }
    let across = vec2(-view.x, view.y) / view.z * p[31].x * p[6].xy;
    var shifted = uv - across * (1.0 - clamp(p[31].y, 0.0, 1.0));
    for (var step = 0u; step < 24u; step++) {
        if (gray(textureSampleLevel(height_map, map_sampler, shifted, 0.0)) >= 1.0 - f32(step) / 24.0) { break; }
        shifted += across / 24.0;
    }
    return shifted;
}

/// The shading normal: the normal map (or the material's constant normal) in the tangent frame, or the interpolated
/// normal where the result faces away from the viewer
fn shading_normal(uv: vec2<f32>, nrm: vec3<f32>, tan: vec3<f32>, bit: vec3<f32>, v: vec3<f32>) -> vec3<f32> {
    var stored = q[2].rgb;
    if (has_map(1u)) { stored = textureSampleLevel(normal_map, map_sampler, uv, 0.0).rgb; }
    let t = stored * 2.0 - 1.0;
    let n = norm(tan * t.x - bit * t.y * p[30].w + nrm * max(t.z, 0.05));
    return select(n, nrm, dot(n, v) < 0.0);
}

/// The path tracer's one diffuse bounce: the light arriving at `point` from one cosine-weighted direction about `n`, a
/// sample of what the diffuse term gathers. A surface it meets sends back its diffuse share of the environment's
/// irradiance, the ambient light and the point lights (shadowed), and its emission; the ground plane its sky light; the
/// open sky the environment
fn bounce(point: vec3<f32>, face: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let u = fract(shadow_seed + vec2(0.3819660, 0.5698403));
    let r = sqrt(u.x);
    let phi = u.y * 2.0 * PI;
    let side = norm(select(cross(n, vec3(0.0, 1.0, 0.0)), cross(n, vec3(1.0, 0.0, 0.0)), abs(n.y) > 0.9));
    let up = cross(n, side);
    let direction = norm(side * (r * cos(phi)) + up * (r * sin(phi)) + n * sqrt(max(1.0 - u.x, 0.0)));
    if (dot(direction, face) <= 0.0) { return vec3(0.0); }

    let ray = Ray(point + face * p[5].w * 1e-4, direction);
    let floor_t = ground_distance(ray, 3.4e38);
    let hit = closest(ray, select(3.4e38, floor_t, floor_t > 0.0));
    if (hit.triangle == MISSED) {
        var sky = p[14].rgb;
        if (flag(6u)) { sky += irradiance(vec3(0.0, 1.0, 0.0)); }
        if (floor_t > 0.0) { return sky * p[40].y; }
        if (flag(6u)) { return environment(direction, 0.0); }
        return vec3(0.0);
    }

    // The surface met, painted by its own material
    let shading = q;
    load_look(hit.triangle);
    let corners = triangles[hit.triangle].xyz;
    let a = vertices[corners.x];
    let b = vertices[corners.y];
    let c = vertices[corners.z];
    let w = hit.weights;
    var normal = norm(a.normal.xyz * w.x + b.normal.xyz * w.y + c.normal.xyz * w.z);
    if (dot(normal, direction) > 0.0) { normal = -normal; }
    var facing = norm(cross(b.position.xyz - a.position.xyz, c.position.xyz - a.position.xyz));
    if (dot(facing, normal) < 0.0) { facing = -facing; }
    let uv = (a.uv.xy * w.x + b.uv.xy * w.y + c.uv.xy * w.z) * p[6].xy;
    var base = q[0].rgb;
    if (has_map(0u)) { base = textureSampleLevel(base_map, map_sampler, uv, 0.0).rgb; }
    var metalness = q[1].y;
    if (has_map(3u)) { metalness = gray(textureSampleLevel(metal_map, map_sampler, uv, 0.0)); }
    var emission = q[4].rgb * q[4].w;
    if (has_map(5u)) { emission = textureSampleLevel(emissive_map, map_sampler, uv, 0.0).rgb * select(1.0, q[4].w, q[4].w > 0.0); }
    var radiance = base * q[0].w + emission;
    if (q[5].w != 1.0) {
        let albedo = base * q[0].w * (1.0 - clamp(metalness, 0.0, 1.0));
        let at = ray.origin + direction * hit.distance;
        var arriving = p[14].rgb;
        if (flag(6u)) { arriving += irradiance(normal); }
        radiance = albedo * arriving + emission;
        for (var index = 0u; index < 2u; index++) {
            let lamp = p[26u + index * 2u];
            let toward = norm(lamp.xyz - at);
            let ndl = dot(normal, toward);
            if (lamp.w != 0.0 && ndl > 0.0 && dot(facing, toward) > 0.0) {
                let shadowed = 1.0 - p[40].w * (1.0 - light_open(at, facing, lamp.xyz));
                radiance += albedo / PI * ndl * p[27u + index * 2u].rgb * shadowed;
            }
        }
    }
    q = shading;
    return radiance;
}

/// A vertex color stored as red + 256 green + 65536 blue in 8 bits each, an exact float
fn vertex_color(stored: f32) -> vec3<f32> {
    let packed = u32(stored);
    return vec3(f32(packed & 255u), f32((packed >> 8u) & 255u), f32(packed >> 16u)) / 255.0;
}

/// A color per triangle (`index` as the mesh stores it), so neighbouring triangles differ; matches the CPU's hash
fn primitive_color(index: u32) -> vec3<f32> {
    // 0x25AA2643 is the CPU's second hash term, 0x5BD1E995 * 0x85EBCA77 wrapped to 32 bits
    var h = (index * 0x9E3779B1u) ^ 0x25AA2643u;
    h ^= h >> 15u;
    h *= 0x2C1B3C6Du;
    h ^= h >> 12u;
    let hash = vec2(f32(h & 0xFFFFu), f32(h >> 16u)) / 65536.0;
    return 0.2 + 0.8 * vec3(hash.x, hash.y, 1.0 - hash.x * hash.y);
}

fn shade(hit: Hit, ray: Ray) -> Shaded {
    load_look(hit.triangle);
    let indices = triangles[hit.triangle].xyz;
    let a = vertices[indices.x];
    let b = vertices[indices.y];
    let c = vertices[indices.z];
    let outward = cross(b.position.xyz - a.position.xyz, c.position.xyz - a.position.xyz);
    if (flag(1u) && dot(outward, ray.direction) > 0.0) { return Shaded(vec3(0.0), 0.0, vec3(1.0)); }
    let w = hit.weights;
    var nrm = norm(a.normal.xyz * w.x + b.normal.xyz * w.y + c.normal.xyz * w.z);
    let interpolated = nrm;
    if (dot(nrm, ray.direction) > 0.0) { nrm = -nrm; }
    let tangent = norm(a.tangent.xyz * w.x + b.tangent.xyz * w.y + c.tangent.xyz * w.z);
    let tan = norm(tangent - nrm * dot(nrm, tangent));
    let bit = cross(nrm, tan) * select(1.0, -1.0, a.tangent.w < 0.0);
    let v = -ray.direction;
    let mesh_uv = a.uv.xy * w.x + b.uv.xy * w.y + c.uv.xy * w.z;
    var uv = mesh_uv * p[6].xy;
    if (has_map(7u)) { uv = parallax(uv, vec3(dot(v, tan), dot(v, bit), dot(v, nrm))); }
    var base = vec4(q[0].rgb, 1.0);
    if (has_map(0u)) { base = textureSampleLevel(base_map, map_sampler, uv, 0.0); }
    var alpha = base.a * q[1].z;
    if (has_map(6u)) { alpha = gray(textureSampleLevel(opacity_map, map_sampler, uv, 0.0)); }
    alpha = clamp(alpha, 0.0, 1.0);
    if (flag(0u)) { return Shaded(vec3(alpha), 1.0, vec3(0.0)); }
    let opacity = select(1.0, alpha, flag(2u));
    var emission = q[4].rgb * q[4].w;
    if (has_map(5u)) {
        emission = textureSampleLevel(emissive_map, map_sampler, uv, 0.0).rgb * select(1.0, q[4].w, q[4].w > 0.0);
    }
    let base_weighted = base.rgb * q[0].w;
    let inspected = u32(p[17].w) % 100u;
    if (inspected != 0u) {
        var shown = emission;
        if (inspected == 2u) {
            shown = mat3x3(vertex_color(a.uv.z), vertex_color(b.uv.z), vertex_color(c.uv.z)) * w;
        } else if (inspected == 3u) {
            shown = vec3(fract(mesh_uv), 0.0);
        } else if (inspected == 4u) {
            shown = norm(outward) * 0.5 + 0.5;
        } else if (inspected == 5u) {
            shown = interpolated * 0.5 + 0.5;
        } else if (inspected == 6u) {
            shown = shading_normal(uv, nrm, tan, bit, v) * 0.5 + 0.5;
        } else if (inspected == 7u) {
            shown = tan * 0.5 + 0.5;
        } else if (inspected == 8u) {
            shown = bit * 0.5 + 0.5;
        } else if (inspected == 9u) {
            shown = primitive_color(triangles[hit.triangle].w & PRIMITIVE_MASK);
        }
        return Shaded(shown, 1.0, vec3(0.0));
    }

    if (q[5].w == 1.0) { return Shaded(base_weighted + emission, opacity, vec3(1.0 - opacity)); }
    var roughness = select(q[1].x, 1.0 - q[5].z, q[5].w == 3.0 || q[5].w == 4.0);
    var metalness = q[1].y;
    var ao = q[1].w;
    if (has_map(2u)) { roughness = gray(textureSampleLevel(rough_map, map_sampler, uv, 0.0)); }
    if (has_map(3u)) { metalness = gray(textureSampleLevel(metal_map, map_sampler, uv, 0.0)); }
    if (has_map(4u)) { ao = gray(textureSampleLevel(ao_map, map_sampler, uv, 0.0)); }

    // The renderer's occlusion opacity weakens the darkening
    ao = 1.0 - p[38].w * (1.0 - clamp(ao, 0.0, 1.0));
    let n = shading_normal(uv, nrm, tan, bit, v);
    var face = norm(outward);
    if (dot(face, nrm) < 0.0) { face = -face; }
    var scattering = q[7].w;
    var scattering_color = q[7].rgb;
    if (has_map(8u)) { scattering = gray(textureSampleLevel(scattering_map, map_sampler, uv, 0.0)); }
    if (has_map(9u)) { scattering_color = textureSampleLevel(scattering_color_map, map_sampler, uv, 0.0).rgb; }
    let surface = Surface(n, v, bit, ray.origin + ray.direction * hit.distance, face, base_weighted,
        clamp(roughness, 0.02, 1.0), clamp(metalness, 0.0, 1.0), clamp(ao, 0.0, 1.0), clamp(scattering, 0.0, 1.0), scattering_color);
    if (q[5].w == 2.0 || q[5].w == 3.0) {
        return Shaded(classic(surface) + emission, opacity, vec3(1.0 - opacity));
    }

    let transmitted = q[12].rgb * q[12].w * (1.0 - surface.metalness);
    return Shaded(physical(surface) + emission, opacity, vec3(1.0 - opacity) + transmitted * opacity);
}
