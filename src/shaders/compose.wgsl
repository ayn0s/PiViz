// Final composition of the bloomed, tone-mapped scene into the window.
//
// - Fades everything out over the window border when the keyboard is hidden, so glows and
//   bloom never end on a hard edge.
// - On a transparent background, additive light (flames, halos, bloom) has color but no alpha:
//   its coverage is derived from its brightness, giving a valid premultiplied image.
// - On the camera background, the scene is projected onto the real keyboard through a
//   homography and screen-blended over the webcam image. A soft halo hugs the line on both
//   sides, and below it, on the real keys, the light of the line multiplies the picture like a
//   lamp would. The smoke is a volume standing on the far edge, raymarched in 3D.

#import bevy_sprite::mesh2d_vertex_output::VertexOutput
#import bevy_sprite::mesh2d_view_bindings::globals

struct Params {
    // x: edge fade width (logical px, 0 = off), y: 1 for a transparent background, zw: window size (logical px)
    settings: vec4<f32>,
    // Linear background color the border fades to on opaque backgrounds.
    background: vec4<f32>,
    // x: 1 for the camera background, y: camera brightness, z: 1 when the projection is valid,
    // w: 1 when the scene shows in full below the line (the flames hang mirrored there)
    camera: vec4<f32>,
    // Camera image within the window, in window uv: xy offset, zw size.
    camera_rect: vec4<f32>,
    // Camera uv -> scene uv homography, by rows.
    to_scene_x: vec4<f32>,
    to_scene_y: vec4<f32>,
    to_scene_w: vec4<f32>,
    // x: the flame line, y: height of the rising area, z: left end of the keys, w: their length,
    // all in scene uv (origin top-left).
    line: vec4<f32>,
    // Smoke volume: x: on, y: focal length (picture widths), z: picture height / width, w: brightness.
    smoke: vec4<f32>,
    // The camera in the volume's frame, in scene pixels; w: the smoke's density.
    smoke_eye: vec4<f32>,
    // Rows of the camera -> volume rotation: along the keys (w: the smoke's speed), up, across.
    smoke_x: vec4<f32>,
    smoke_y: vec4<f32>,
    smoke_z: vec4<f32>,
    // x: length along the keys, y: height, z: half depth at the top (scene px), w: left end (scene uv).
    smoke_box: vec4<f32>,
    // Glow colors along the keyboard, low to high.
    smoke_colors: array<vec4<f32>, 8>,
}

@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> params: Params;
@group(#{MATERIAL_BIND_GROUP}) @binding(1) var scene: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(2) var scene_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(3) var camera: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(4) var camera_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(5) var noise: texture_3d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(6) var noise_sampler: sampler;

fn to_srgb(c: vec3<f32>) -> vec3<f32> {
    return select(1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055, c * 12.92, c <= vec3(0.0031308));
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3(2.4)), c / 12.92, c <= vec3(0.04045));
}

// The scene, black outside it.
fn scene_at(s: vec2<f32>) -> vec3<f32> {
    if any(s < vec2(0.0)) || any(s > vec2(1.0)) {
        return vec3(0.0);
    }
    return clamp(textureSampleLevel(scene, scene_sampler, s, 0.0).rgb, vec3(0.0), vec3(1.0));
}

// The light the line gives off around `x` (scene uv): the scene just above the line, averaged
// along it so the light spreads to the neighboring keys.
fn line_light(x: f32) -> vec3<f32> {
    let v = params.line.x - params.line.y * 0.03;
    var sum = vec3(0.0);
    var weights = 0.0;
    for (var i = -4; i <= 4; i++) {
        let w = exp(-f32(i * i) / 8.0);
        sum += scene_at(vec2(x + f32(i) * 0.006, v)) * w;
        weights += w;
    }
    return sum / weights;
}

// How far the mirrored smoke goes below the line, as a fraction of the smoke's height.
const MIRROR_DEPTH: f32 = 0.5;
// Brightness of the mirrored smoke below the line, away from it: right under the line it is as
// bright as above, so the glow over a played key stays round.
const MIRROR_STRENGTH: f32 = 0.3;
// Distance over which the mirrored smoke fades to that brightness, in scene pixels.
const MIRROR_FADE: f32 = 18.0;

// Smooth 3D noise from the tiling texture, -1..1.
fn noise3(p: vec3<f32>) -> f32 {
    return textureSampleLevel(noise, noise_sampler, p, 0.0).r * 2.0 - 1.0;
}

fn fbm3(p: vec3<f32>, octaves: i32) -> f32 {
    var v = 0.0;
    var a = 0.5;
    var q = p;
    for (var i = 0; i < octaves; i++) {
        v += a * noise3(q);
        q = q * 2.03 + vec3(0.31, 0.17, 0.43);
        a *= 0.5;
    }
    return v;
}

// Smoke density at `q`, in scene pixels: x along the keys from the left end, y up from the
// line, z across the keyboard. Like the flat smoke: a domain-warped fractal noise drifting up,
// thick on the line and thinning out with height, here also spreading in depth as it rises.
fn smoke_density(q: vec3<f32>, t: f32) -> f32 {
    let size = params.smoke_box;
    let h = clamp(q.y / size.y, 0.0, 1.0);
    let spread = size.z * (0.3 + 0.7 * h);
    let across = exp(-q.z * q.z / (spread * spread));
    let ends = smoothstep(0.0, 60.0, q.x) * smoothstep(0.0, 60.0, size.x - q.x);
    let envelope = (1.0 - h) * (1.0 - h) * across * ends;
    // Where the smoke would be invisible anyway, skip the noise: it is most of the cost.
    if envelope < 0.01 {
        return 0.0;
    }
    // Features about 50 px: the texture tiles every 400 px and its cells are an eighth of it.
    let p = vec3(q.x, q.y - t * 40.0, q.z) / 400.0;
    // The warp bends the noise in all three directions, more as the smoke rises: small curls
    // inside the larger puffs, as in the flat smoke.
    let warp = vec3(
        fbm3(p * 0.8 + vec3(0.0, -t * 0.02, 0.0), 2),
        fbm3(p * 0.8 + vec3(0.71, 0.29 - t * 0.017, 0.13), 2),
        fbm3(p * 0.8 + vec3(0.37, 0.11 - t * 0.015, 0.53), 2),
    );
    let n = fbm3(p + warp * 0.2 * (0.4 + 0.6 * h), 5);
    let near = exp(-q.y / 20.0);
    // Puffs where the noise is high, and thin wisps along its ridges, with clear gaps between:
    // a uniform fog would read as flat again.
    // A higher density lowers the threshold: fewer gaps.
    let shift = 0.2 * (params.smoke_eye.w - 1.0);
    let puffs = smoothstep(0.05 + 0.25 * h - 0.3 * near - shift, 0.4 - 0.1 * near - shift, n);
    let wisps = pow(max(1.0 - abs(n * 5.0), 0.0), 8.0) * 0.9;
    let d = max(puffs, wisps * (0.4 + 0.6 * h));
    return d * envelope;
}

// The glow color at `u` along the keyboard (0: low end, 1: high end).
fn smoke_color(u: f32) -> vec3<f32> {
    let x = clamp(u, 0.0, 1.0) * 7.0;
    let i = min(u32(x), 6u);
    return mix(params.smoke_colors[i].rgb, params.smoke_colors[i + 1u].rgb, x - f32(i));
}

fn hash12(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2(12.9898, 78.233))) * 43758.5453);
}

// The light the smoke volume sends along the camera ray through `cam_uv`: the ray crosses the
// volume's box, and glowing smoke is gathered at evenly spaced points (offset per pixel, so the
// steps do not show as bands), each dimmed by the smoke in front of it. Below the line, the box
// goes on with the smoke mirrored and much fainter: a soft glow on the keys, as if they
// reflected it.
fn volume_smoke(cam_uv: vec2<f32>, pixel: vec2<f32>) -> vec3<f32> {
    let f = params.smoke.y;
    let d = vec3((cam_uv.x - 0.5) / f, (cam_uv.y - 0.5) * params.smoke.z / f, 1.0);
    let dir = normalize(vec3(
        dot(params.smoke_x.xyz, d),
        dot(params.smoke_y.xyz, d),
        dot(params.smoke_z.xyz, d),
    ));
    let eye = params.smoke_eye.xyz;
    let size = params.smoke_box;
    let lo = vec3(0.0, -size.y * MIRROR_DEPTH, -size.z);
    let hi = vec3(size.x, size.y, size.z);
    let inv = 1.0 / select(dir, vec3(1e-6), abs(dir) < vec3(1e-6));
    let a = (lo - eye) * inv;
    let b = (hi - eye) * inv;
    let t_in = max(max(max(min(a.x, b.x), min(a.y, b.y)), min(a.z, b.z)), 0.0);
    let t_out = min(min(max(a.x, b.x), max(a.y, b.y)), max(a.z, b.z));
    if t_out <= t_in {
        return vec3(0.0);
    }
    // Played notes heat the smoke above them.
    let mid = eye + dir * (t_in + t_out) * 0.5;
    let heat = dot(line_light(size.w + mid.x / params.settings.z), vec3(0.2126, 0.7152, 0.0722));

    let steps = 20;
    let dt = (t_out - t_in) / f32(steps);
    var t = t_in + dt * hash12(pixel);
    var transmittance = 1.0;
    var light = vec3(0.0);
    for (var i = 0; i < steps; i++) {
        let q = eye + dir * t;
        let strength = select(
            1.0,
            mix(MIRROR_STRENGTH, 1.0, exp(-abs(q.y) / MIRROR_FADE)),
            q.y < 0.0,
        );
        let time = globals.time * params.smoke_x.w;
        let density = smoke_density(vec3(q.x, abs(q.y), q.z), time) * strength;
        if density > 0.001 {
            // Brighter close to the line, where it is hottest.
            let glow = smoke_color(q.x / size.x) * (1.0 + 2.5 * exp(-abs(q.y) / 12.0));
            light += transmittance * density * dt * 0.015 * glow;
            transmittance *= exp(-density * dt * 0.006);
        }
        t += dt;
    }
    // A soft ceiling: thick smoke saturates instead of clipping.
    return vec3(1.0) - exp(-light * params.smoke.w * (1.0 + 3.0 * heat));
}

fn over_camera(uv: vec2<f32>, pixel: vec2<f32>) -> vec4<f32> {
    let cam_uv = (uv - params.camera_rect.xy) / params.camera_rect.zw;
    if any(cam_uv < vec2(0.0)) || any(cam_uv > vec2(1.0)) {
        return vec4(0.0, 0.0, 0.0, 1.0);
    }
    var base = textureSampleLevel(camera, camera_sampler, cam_uv, 0.0).rgb * params.camera.y;

    var light = vec3(0.0);
    let p = vec3(cam_uv, 1.0);
    let w = dot(params.to_scene_w.xyz, p);
    if params.camera.z > 0.5 && w > 1e-6 {
        let s = vec2(dot(params.to_scene_x.xyz, p), dot(params.to_scene_y.xyz, p)) / w;
        let size = params.settings.zw;
        let px = s * size;
        // How far in front of the line, in rising-area heights: the real keys.
        let below = (s.y - params.line.x) / max(params.line.y, 1e-4);
        // The line itself is a soft glow on both sides, in its color and brighter where notes
        // are played: a sharp seam would stand apart from the picture.
        var tint = line_light(s.x);
        // From the low end (0) to the high end (1) of the keys: the line stops with them.
        let along = (s.x - params.line.z) / max(params.line.w, 1e-4);
        if params.smoke.x > 0.5 {
            tint += smoke_color(along) * params.smoke.w;
        }
        let ends = smoothstep(-0.005, 0.015, along) * smoothstep(-0.005, 0.015, 1.0 - along);
        let glow = tint * ends;
        let from_line = abs(below);
        light += glow * (exp(-from_line / 0.008) * 0.45 + exp(-from_line / 0.03) * 0.5);
        if below > 0.0 {
            // The line lights the keys: their own color, tinted and brightened, so white keys
            // glow and black keys stay dark, as under a real light.
            let lamp = glow * exp(-below / 0.05);
            base = min(base * (vec3(1.0) + lamp * 3.0), vec3(1.0));
            // The round glows of played keys are centered on the line: their lower half shows
            // too (the scene itself, not a mirror: notes start at the line, so none shows here),
            // fading out over the keys. With the flames, the whole scene below the line shows:
            // they hang there, mirrored.
            let sides = smoothstep(0.0, max(params.settings.x, 1.0), min(px.x, size.x - px.x));
            // The scene ends a little below the line, where the bloom still has light: fade
            // over the whole way down to that edge, or it would end on a sharp line on the keys.
            let room = clamp((1.0 - s.y) / max(1.0 - params.line.x, 1e-4), 0.0, 1.0);
            let to_edge = smoothstep(0.0, 0.8, room);
            let reach = select(1.0 - smoothstep(0.0, 0.1, below), to_edge, params.camera.w > 0.5);
            light += scene_at(s) * reach * sides;
        } else if all(s >= vec2(0.0)) && all(s <= vec2(1.0)) {
            // The scene's borders would otherwise end on a hard line in the middle of the image:
            // fade them as without a keyboard, the top (often squeezed by the perspective) more.
            let edge = min(min(px.x, size.x - px.x), min(px.y, size.y - px.y));
            let fade = smoothstep(0.0, max(params.settings.x, 1.0), edge) * smoothstep(0.0, 0.15, s.y);
            light += scene_at(s) * fade;
        }
    }
    if params.smoke.x > 0.5 {
        light += volume_smoke(cam_uv, pixel);
    }
    // Screen blend on display-encoded values, like the "Screen" blend mode of video tools.
    let a = to_srgb(base);
    let b = to_srgb(min(light, vec3(1.0)));
    return vec4(to_linear(1.0 - (1.0 - a) * (1.0 - b)), 1.0);
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    if params.camera.x > 0.5 {
        return over_camera(in.uv, in.position.xy);
    }
    let c = textureSample(scene, scene_sampler, in.uv);

    let size = params.settings.zw;
    let px = in.uv * size;
    let edge = min(min(px.x, size.x - px.x), min(px.y, size.y - px.y));
    var fade = 1.0;
    if params.settings.x > 0.0 {
        fade = smoothstep(0.0, params.settings.x, edge);
    }

    if params.settings.y > 0.5 {
        let alpha = clamp(max(c.a, max(c.r, max(c.g, c.b))), 0.0, 1.0);
        return vec4(c.rgb, alpha) * fade;
    }
    return vec4(mix(params.background.rgb, c.rgb, fade), 1.0);
}
