// Batched 2D primitives for PiViz: beveled notes, light beams, flames or smoke along the line
// (rising or hanging), additive rects.
//
// Per-vertex data (see draw.rs):
//   local: offset from the quad center, in pixels
//   shape: (half width, half height, param, kind)
//   color: linear HDR color
// Output is premultiplied: alpha 0 means purely additive light.

#import bevy_sprite::mesh2d_functions as mesh_functions

// x: relief strength, y: halo strength, z: hit line y (world), w: top of the screen (world)
@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> params: vec4<f32>;
// x: the line's effect (0 flames, 1 smoke), y: its density (1 = normal)
@group(#{MATERIAL_BIND_GROUP}) @binding(1) var<uniform> line_fx: vec4<f32>;

struct Vertex {
    @builtin(instance_index) instance_index: u32,
    @location(0) position: vec3<f32>,
    @location(2) local: vec2<f32>,
    @location(3) shape: vec4<f32>,
    @location(4) color: vec4<f32>,
};

struct VertexOutput {
    @builtin(position) clip: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) shape: vec4<f32>,
    @location(2) color: vec4<f32>,
    @location(3) world: vec2<f32>,
};

@vertex
fn vertex(v: Vertex) -> VertexOutput {
    var out: VertexOutput;
    let world_from_local = mesh_functions::get_world_from_local(v.instance_index);
    let world = mesh_functions::mesh2d_position_local_to_world(world_from_local, vec4(v.position, 1.0));
    out.clip = mesh_functions::mesh2d_position_world_to_clip(world);
    out.local = v.local;
    out.shape = v.shape;
    out.color = v.color;
    out.world = world.xy;
    return out;
}

const HALO_MARGIN: f32 = 16.0;

fn sd_round_box(p: vec2<f32>, half: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - half + vec2(r);
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

// A raised, rounded bar lit from the upper left.
fn note(in: VertexOutput) -> vec4<f32> {
    let half = in.shape.xy;
    let lit = in.shape.z;
    let relief = params.x;
    let p = in.local;
    let r = min(min(half.x, half.y), 5.0);
    let d = sd_round_box(p, half, r);

    let e = 0.75;
    let grad = vec2(
        sd_round_box(p + vec2(e, 0.0), half, r) - sd_round_box(p - vec2(e, 0.0), half, r),
        sd_round_box(p + vec2(0.0, e), half, r) - sd_round_box(p - vec2(0.0, e), half, r),
    );
    let g = grad / max(length(grad), 1e-4);

    // Bevel: the surface rises over `bevel` pixels from the edge, then a gently curved top.
    let bevel = max(min(half.x * 0.55, 7.0), 1.0);
    let t = clamp(-d / bevel, 0.0, 1.0);
    let tilt = (1.0 - t) * (1.0 - t) * 2.2 * relief;
    let across = clamp(p.x / half.x, -1.0, 1.0) * 0.45 * relief;
    let n = normalize(vec3(g * tilt + vec2(across, 0.0), 1.0));

    let l = normalize(vec3(-0.42, 0.62, 0.66));
    let h = normalize(l + vec3(0.0, 0.0, 1.0));
    let diffuse = max(dot(n, l), 0.0);
    let spec = pow(max(dot(n, h), 0.0), 60.0);

    let base = in.color.rgb;
    let along = clamp(0.5 - 0.5 * p.y / half.y, 0.0, 1.0);
    var col = base * mix(1.0, (0.35 + 0.75 * diffuse) * (0.85 + 0.3 * along), min(relief, 1.0));
    col += base * pow(1.0 - t, 3.0) * 0.6;
    col += mix(base, vec3(1.0), 0.6) * spec * (0.9 + 1.5 * lit) * relief;
    // Dark contour keeps touching notes apart.
    col *= 0.45 + 0.55 * smoothstep(0.0, 1.5, -d);
    // Notes being played burn hotter where they meet the keyboard.
    let heat = lit * exp(-max(in.world.y - params.z, 0.0) / 40.0);
    col += base * heat * 2.5;

    let coverage = clamp(0.5 - d, 0.0, 1.0);
    let reach = 3.0 + 6.0 * lit;
    // Fades out before the quad edge (HALO_MARGIN in draw.rs) so no box is visible.
    let fade = 1.0 - smoothstep(HALO_MARGIN * 0.5, HALO_MARGIN, d);
    let halo = exp(-max(d, 0.0) / reach) * params.y * (0.12 + 0.5 * lit) * fade;
    // Bars dissolve over the top third of the screen instead of being cut by the edge.
    let fade_start = params.w - (params.w - params.z) * 0.35;
    let vanish = 1.0 - smoothstep(fade_start, params.w, in.world.y);
    return vec4(col * coverage + base * halo * (1.0 - coverage), coverage) * vanish;
}

// Vertical light rising from its bottom edge.
fn beam(in: VertexOutput) -> vec4<f32> {
    let half = in.shape.xy;
    let fy = clamp((in.local.y + half.y) / (2.0 * half.y), 0.0, 1.0);
    let fx = in.local.x / half.x;
    // Fades across as well as up, down to zero before the sides: no straight edge.
    let across = exp(-fx * fx * 2.5) * (1.0 - smoothstep(0.7, 1.0, abs(fx)));
    let i = pow(1.0 - fy, 2.2) * across;
    return vec4(in.color.rgb * i, 0.0);
}

fn hash(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453);
}

fn value_noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(
        mix(hash(i), hash(i + vec2(1.0, 0.0)), u.x),
        mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), u.x),
        u.y,
    );
}

// Rotating each octave hides the axes of the noise lattice.
const OCTAVE_ROT = mat2x2<f32>(0.8, 0.6, -0.6, 0.8);

// Fractal sum of value noise, 0..1.
fn fbm(p: vec2<f32>) -> f32 {
    var v = 0.0;
    var a = 0.5;
    var q = p;
    for (var i = 0; i < 5; i++) {
        v += a * value_noise(q);
        q = OCTAVE_ROT * q * 2.03 + vec2(17.0, 9.2);
        a *= 0.5;
    }
    return v;
}

// Flickering flame rising from the bottom edge (or hanging from the top edge when `down`):
// pointed tongues of a domain-warped noise, over a bright core on the line. A higher `density`
// lets more tongues through.
// `param` is the animation time; color alpha is the edge fade: the fraction of the half-width
// over which the sides fade out (1 = single tapering flame, small = wide strip with soft ends).
fn flames(in: VertexOutput, down: bool, density: f32) -> vec4<f32> {
    let half = in.shape.xy;
    let t = in.shape.z;
    let x = in.world.x;
    // Height above the line; hanging flames measure it downward so they also move away from it.
    let y = select(in.local.y, -in.local.y, down) + half.y;

    // The crest height wanders slowly along the line, so the top is never flat.
    let crest = 0.45 + 0.55 * fbm(vec2(x * 0.007, t * 0.35));
    let fy = clamp(y / (2.0 * half.y * crest), 0.0, 1.0);

    // Single flames narrow toward their tip; every flame reaches exactly zero at the quad sides.
    let edge_fade = in.color.a;
    let taper = max(1.0 - fy * 0.7 * edge_fade, 0.05);
    let fx = in.local.x / (half.x * taper);
    let side = smoothstep(0.0, 1.0, clamp((1.0 - abs(fx)) / edge_fade, 0.0, 1.0));

    // World-space noise, stretched vertically into tongues and curled by a domain warp.
    let p = vec2(x * 0.024, y * 0.016 - t * 1.6);
    let warp = fbm(p * 0.8 + vec2(t * 0.1, -t * 0.3));
    let n = fbm(p + vec2(warp * 1.6 - 0.8, warp * 0.8));
    // The threshold rises with height: only the strongest tongues reach the top, as pointed tips.
    let thr = 0.28 + 0.62 * fy - 0.15 * (density - 1.0);
    let tongues = smoothstep(thr, thr + 0.18, n) * (1.0 - smoothstep(0.7, 1.0, fy));
    let wisps = smoothstep(0.5, 0.8, n) * (1.0 - fy) * (1.0 - fy) * 0.3 * density;
    let core = exp(-y / 2.0) * 1.2 + exp(-y / 9.0) * 0.35;

    let i = (tongues + wisps + core) * side;
    // The hottest parts drift toward white.
    let col = in.color.rgb * i + vec3(max(i - 0.8, 0.0) * 0.6);
    return vec4(col, 0.0);
}

// Gradient noise (Inigo Quilez): smooth everywhere, without the blocky creases of value noise.
fn grad_hash(p: vec2<f32>) -> vec2<f32> {
    let q = vec2(dot(p, vec2(127.1, 311.7)), dot(p, vec2(269.5, 183.3)));
    return -1.0 + 2.0 * fract(sin(q) * 43758.5453);
}

fn gradient_noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    // Quintic fade: its second derivative is continuous too, so the lattice never shows.
    let u = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    let a = dot(grad_hash(i), f);
    let b = dot(grad_hash(i + vec2(1.0, 0.0)), f - vec2(1.0, 0.0));
    let c = dot(grad_hash(i + vec2(0.0, 1.0)), f - vec2(0.0, 1.0));
    let d = dot(grad_hash(i + vec2(1.0, 1.0)), f - vec2(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

// Fractal sum of gradient noise, roughly -0.7..0.7.
fn smoke_fbm(p: vec2<f32>) -> f32 {
    var v = 0.0;
    var a = 0.5;
    var q = p;
    for (var i = 0; i < 5; i++) {
        v += a * gradient_noise(q);
        q = OCTAVE_ROT * q * 2.02 + vec2(1.7, 9.2);
        a *= 0.5;
    }
    return v;
}

// Glowing smoke rising from the bottom edge (or hanging from the top edge when `down`).
//
// The density is a domain-warped fractal noise (fbm(p + fbm(p + fbm(p)))), the classic technique
// for procedural smoke: each warp layer drifts up at its own speed, so the wisps rise, curl and
// morph instead of scrolling as a rigid texture. The warp grows with height: straight near the
// line, turbulent higher up. Density thins out as it rises and reaches exactly zero at every edge
// of the quad, so the smoke has no visible boundary.
//
// `param` is the animation time; color alpha is the edge fade: the fraction of the half-width
// over which the sides fade out (1 = a single plume, small = a wide strip with soft ends). A
// higher `density` fills the gaps between wisps.
fn smoke(in: VertexOutput, down: bool, density: f32) -> vec4<f32> {
    let half = in.shape.xy;
    let t = in.shape.z;
    let x = in.world.x;
    // Height above the line; hanging smoke measures it downward so it also moves away from it.
    let y = select(in.local.y, -in.local.y, down) + half.y;
    // 0 on the line, 1 at the far edge of the quad.
    let h = clamp(y / (2.0 * half.y), 0.0, 1.0);

    // A plume starts narrow and spreads as it rises; a strip keeps its width. Both reach zero at
    // the quad sides.
    let edge_fade = in.color.a;
    let width = mix(1.0, 0.45 + 0.55 * h, edge_fade);
    let fx = in.local.x / (half.x * width);
    let side = smoothstep(0.0, 1.0, clamp((1.0 - abs(fx)) / edge_fade, 0.0, 1.0));

    // World space, so the strip and the plumes over it show the same smoke.
    let p = vec2(x, y) / 70.0;
    let q = vec2(
        smoke_fbm(p + vec2(0.0, -t * 0.35)),
        smoke_fbm(p + vec2(5.2, 1.3) + vec2(t * 0.05, -t * 0.3)),
    );
    let r = vec2(
        smoke_fbm(p + 2.0 * q + vec2(1.7, 9.2) + vec2(0.0, -t * 0.6)),
        smoke_fbm(p + 2.0 * q + vec2(8.3, 2.8) + vec2(0.0, -t * 0.55)),
    );
    let n = smoke_fbm(p + 2.5 * r * (0.35 + 0.65 * h) + vec2(0.0, -t * 0.8));

    // Close to the line the smoke is thick: a lower threshold fills the gaps between wisps and
    // it glows brighter. Both ease off within about twenty pixels.
    let near = exp(-y / 20.0);
    // The threshold rises with height: thick near the line, only the densest wisps reach high.
    let shift = 0.2 * (density - 1.0);
    let filled = smoothstep(-0.15 + 0.35 * h - 0.35 * near - shift, 0.55 - 0.2 * near - shift, n);
    // Zero, with zero slope, at the far edge: the smoke dissolves instead of being cut.
    let envelope = (1.0 - h) * (1.0 - h);
    let amount = filled * envelope * (0.9 + 1.6 * near);

    // The hot seam on the line itself, with a short glow above it.
    let seam = exp(-y / 1.3) + exp(-y / 6.0) * 0.25;

    // Smoke loses some of its color as it rises and cools.
    let base = in.color.rgb;
    let luma = dot(base, vec3(0.2126, 0.7152, 0.0722));
    let cooled = mix(base, vec3(luma), 0.35 * h);
    let col = (cooled * amount + base * seam + vec3(max(seam - 0.8, 0.0) * 0.5)) * side;
    return vec4(col, 0.0);
}

// The effect chosen for the line, rising or hanging.
fn line_effect(in: VertexOutput, down: bool) -> vec4<f32> {
    if line_fx.x > 0.5 {
        return smoke(in, down, line_fx.y);
    }
    return flames(in, down, line_fx.y);
}

// Additive rectangle with anti-aliased sides.
fn flat_rect(in: VertexOutput) -> vec4<f32> {
    let ax = clamp(in.shape.x - abs(in.local.x) + 0.5, 0.0, 1.0);
    return vec4(in.color.rgb * ax, 0.0);
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    switch u32(in.shape.w + 0.5) {
        case 0u: { return note(in); }
        case 1u: { return beam(in); }
        case 2u: { return line_effect(in, false); }
        case 4u: { return line_effect(in, true); }
        default: { return flat_rect(in); }
    }
}
