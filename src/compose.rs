//! Cameras and final composition.
//!
//! The scene camera (HDR, bloom, tone mapping) renders into an offscreen image. A second camera,
//! the only one drawing to the window, shows that image through `shaders/compose.wgsl` (which fades
//! the window border, builds the alpha channel for the transparent background, or blends it over
//! the webcam image), then draws egui on top, so the panel is neither bloomed nor faded.
//!
//! The scene is laid out and rendered for the [`Canvas`]: the window itself, or a fixed
//! 1920 × 1080 while the virtual webcam sends it, which the window then shows scaled to fit.
//!
//! Over the camera, the smoke is not part of the flat scene: the composition raymarches it as a
//! volume standing on the far edge of the real keyboard, placed in 3D from the reference points
//! and the camera's focal length (see [`smoke_frame`]).

use crate::colors::Palette;
use crate::keyboard::Layout;
use crate::keydetect;
use crate::notes::{MAX_NOTES_3D, NotesInSpace};
use crate::persist::Session;
use crate::settings::{Background, LineEffect, Settings};
use crate::shared::Frame;
use crate::virtual_camera;
use crate::webcam::{self, Webcam};
use bevy::asset::{RenderAssetUsages, load_internal_asset, uuid_handle};
use bevy::camera::visibility::RenderLayers;
use bevy::camera::{Hdr, ImageRenderTarget, RenderTarget};
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::mesh::MeshVertexBufferLayoutRef;
use bevy::post_process::bloom::Bloom;
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, BlendState, Extent3d, RenderPipelineDescriptor, ShaderType,
    SpecializedMeshPipelineError, TextureDimension, TextureFormat,
};
use bevy::shader::ShaderRef;
use bevy::sprite_render::{AlphaMode2d, Material2d, Material2dKey, Material2dPlugin};
use bevy::window::PrimaryWindow;
use bevy_egui::{EguiGlobalSettings, PrimaryEguiContext};

/// `shaders/compose.wgsl`, embedded in the binary under this fixed id.
const COMPOSE_SHADER: Handle<Shader> = uuid_handle!("2f9d6c41-8b7e-4a35-b0c2-71e94d5a3f86");
/// Render layer of the composition quad, seen by the composition camera and the virtual webcam's.
pub const COMPOSE_LAYER: usize = 1;
/// Height of the smoke volume over the camera, in scene pixels.
const SMOKE_HEIGHT: f32 = 170.0;
/// Half the depth of the smoke volume at its top, in white keys: the smoke spreads as it rises.
const SMOKE_DEPTH: f32 = 0.8;
/// Glow colors passed to the smoke volume, from the low to the high end of the keyboard.
const SMOKE_COLORS: usize = 8;
/// Voxels along each side of the smoke noise texture.
const NOISE_SIZE: u32 = 32;
/// Random values along each side of the noise lattice: features are `NOISE_SIZE / NOISE_CELLS`
/// voxels wide, and the texture tiles.
const NOISE_CELLS: u32 = 8;

/// The scene camera (bloom, tone mapping), rendering offscreen.
#[derive(Component)]
pub struct MainCamera;

/// The picture the scene is laid out and rendered for: the window, or while the virtual webcam
/// sends it, a fixed size that does not depend on the window (shown in it scaled to fit).
#[derive(Resource, Clone, Copy, PartialEq, Debug)]
pub struct Canvas {
    /// Size the scene is laid out for, in logical pixels.
    pub size: Vec2,
    /// Physical pixels of the scene image per logical pixel.
    pub scale: f32,
    /// Where the canvas is shown in the window, in logical pixels from its top-left corner.
    pub rect: Rect,
}

impl Default for Canvas {
    fn default() -> Self {
        Self {
            size: Vec2::ONE,
            scale: 1.0,
            rect: Rect::from_corners(Vec2::ZERO, Vec2::ONE),
        }
    }
}

#[derive(Component)]
/// The full-window quad drawn by the composition camera.
struct ComposeQuad;

#[derive(ShaderType, Clone, Copy, PartialEq)]
/// Uniform of `compose.wgsl`; mirrored field by field by its `Params` struct.
struct ComposeParams {
    /// x: edge fade width, y: transparent background, zw: window size (logical px).
    settings: Vec4,
    /// Linear background color the border fades to.
    background: Vec4,
    /// x: camera background, y: camera brightness, z: the scene has a valid projection, w: the
    /// scene shows in full below the line (the flames' mirror) rather than only near it.
    camera: Vec4,
    /// Camera image within the window, in window uv: xy offset, zw size.
    camera_rect: Vec4,
    /// Camera uv -> scene uv homography, by rows.
    to_scene_x: Vec4,
    /// Second row of the camera → scene homography.
    to_scene_y: Vec4,
    /// Third row of the camera → scene homography (the perspective divisor).
    to_scene_w: Vec4,
    /// x: the flame line, y: height of the rising area, z: left end of the keys, w: their
    /// length, all in scene uv (origin top-left).
    line: Vec4,
    /// Smoke volume over the camera. x: on, y: focal length (picture widths), z: picture height
    /// over width, w: brightness.
    smoke: Vec4,
    /// Where the camera is in the smoke volume's frame, in scene pixels; w: the smoke's density.
    smoke_eye: Vec4,
    /// First row of the camera → smoke volume rotation: along the keys, low to high; w: the
    /// smoke's speed.
    smoke_x: Vec4,
    /// Second row: straight up.
    smoke_y: Vec4,
    /// Third row: across the keyboard.
    smoke_z: Vec4,
    /// x: length along the keys, y: height, z: half depth at the top (scene pixels), w: the left
    /// end of the keys in scene uv.
    smoke_box: Vec4,
    /// Glow colors along the keyboard, low to high (linear).
    smoke_colors: [Vec4; SMOKE_COLORS],
    /// 3D notes: x: how many, y: brightness, z: the top of their rise (pixels above the line),
    /// w: their glow (the halo setting).
    notes_info: Vec4,
    /// Rows of the camera → scene plane map (see [`SmokeFrame::to_plane`]); w: where the
    /// camera is in that frame.
    notes_plane: [Vec4; 3],
    /// x: width of a screen pixel at unit distance, in scene pixels, for smooth edges; y: depth
    /// of the notes (fraction of their width); z: their opacity in the middle; w: how far their
    /// halo reaches.
    notes_aa: Vec4,
    /// The 3D notes, two vectors each (see [`NotesInSpace`]).
    notes: [Vec4; 2 * MAX_NOTES_3D],
}

impl Default for ComposeParams {
    // Written out: arrays this long have no derived `Default`.
    fn default() -> Self {
        Self {
            settings: Vec4::ZERO,
            background: Vec4::ZERO,
            camera: Vec4::ZERO,
            camera_rect: Vec4::ZERO,
            to_scene_x: Vec4::ZERO,
            to_scene_y: Vec4::ZERO,
            to_scene_w: Vec4::ZERO,
            line: Vec4::ZERO,
            smoke: Vec4::ZERO,
            smoke_eye: Vec4::ZERO,
            smoke_x: Vec4::ZERO,
            smoke_y: Vec4::ZERO,
            smoke_z: Vec4::ZERO,
            smoke_box: Vec4::ZERO,
            smoke_colors: [Vec4::ZERO; SMOKE_COLORS],
            notes_info: Vec4::ZERO,
            notes_plane: [Vec4::ZERO; 3],
            notes_aa: Vec4::ZERO,
            notes: [Vec4::ZERO; 2 * MAX_NOTES_3D],
        }
    }
}

#[derive(Asset, TypePath, AsBindGroup, Clone)]
/// Material of the composition quad.
struct ComposeMaterial {
    #[uniform(0)]
    /// Shader parameters, see [`ComposeParams`].
    params: ComposeParams,
    #[texture(1)]
    #[sampler(2)]
    /// The scene camera's output: bloomed, tone-mapped scene.
    scene: Handle<Image>,
    #[texture(3)]
    #[sampler(4)]
    /// The latest webcam frame (owned by [`Webcam`]).
    camera: Handle<Image>,
    #[texture(5, dimension = "3d")]
    #[sampler(6)]
    /// Tiling 3D noise the smoke volume is made of.
    noise: Handle<Image>,
}

impl Material2d for ComposeMaterial {
    fn fragment_shader() -> ShaderRef {
        COMPOSE_SHADER.into()
    }

    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Blend
    }

    // The shader already outputs the final premultiplied pixel: write it as is.
    fn specialize(
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        _key: Material2dKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        if let Some(fragment) = descriptor.fragment.as_mut() {
            for target in fragment.targets.iter_mut().flatten() {
                target.blend = Some(BlendState::REPLACE);
            }
        }
        Ok(())
    }
}

#[derive(Resource)]
/// Handles that systems need to find again.
struct ComposeHandles {
    /// The offscreen image the scene camera renders into.
    scene: Handle<Image>,
    /// The composition quad's material.
    material: Handle<ComposeMaterial>,
}

/// Sets up both cameras and the final composition.
pub struct ComposePlugin;

impl Plugin for ComposePlugin {
    fn build(&self, app: &mut App) {
        load_internal_asset!(
            app,
            COMPOSE_SHADER,
            "shaders/compose.wgsl",
            Shader::from_wgsl
        );
        app.add_plugins(Material2dPlugin::<ComposeMaterial>::default())
            .init_resource::<Canvas>()
            .add_systems(Startup, setup)
            // Before anything lays out the scene for it.
            .add_systems(First, update_canvas)
            .add_systems(
                Update,
                (fit_to_canvas, sync_material).chain().in_set(Frame::Draw),
            );
    }
}

#[allow(clippy::too_many_arguments)]
/// Creates the scene image, the scene camera (HDR, bloom, tone mapping), the composition camera
/// that also draws egui, and the full-window quad.
fn setup(
    mut commands: Commands,
    window: Single<&Window, With<PrimaryWindow>>,
    mut images: ResMut<Assets<Image>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ComposeMaterial>>,
    mut egui: ResMut<EguiGlobalSettings>,
    settings: Res<Settings>,
    webcam: Res<Webcam>,
) {
    let mut image = Image::new_target_texture(
        window.physical_width().max(1),
        window.physical_height().max(1),
        TextureFormat::Rgba16Float,
        None,
    );
    // GPU-only, and redrawn every frame: no CPU copy, nothing to carry over on resize.
    image.data = None;
    image.copy_on_resize = false;
    let scene = images.add(image);

    commands.spawn((
        MainCamera,
        Camera2d,
        Hdr,
        Tonemapping::TonyMcMapface,
        DebandDither::Enabled,
        Bloom {
            intensity: settings.bloom,
            ..Bloom::NATURAL
        },
        RenderTarget::Image(ImageRenderTarget {
            handle: scene.clone(),
            scale_factor: window.scale_factor(),
        }),
    ));

    // The only camera drawing to the window: the composed scene, then egui on top. One camera
    // means no textures shared between window cameras (a source of one-frame glitches), and the
    // panel is neither bloomed, tone-mapped nor faded.
    egui.auto_create_primary_context = false;
    commands.spawn((
        PrimaryEguiContext,
        Camera2d,
        Camera {
            order: 1,
            clear_color: ClearColorConfig::Custom(Color::NONE),
            ..default()
        },
        Tonemapping::None,
        DebandDither::Disabled,
        Msaa::Off,
        RenderLayers::layer(COMPOSE_LAYER),
    ));

    let material = materials.add(ComposeMaterial {
        params: ComposeParams::default(),
        scene: scene.clone(),
        camera: webcam.image.clone(),
        noise: images.add(noise_texture()),
    });
    commands.spawn((
        ComposeQuad,
        Mesh2d(meshes.add(Rectangle::new(1.0, 1.0))),
        MeshMaterial2d(material.clone()),
        Transform::from_scale(Vec3::new(window.width(), window.height(), 1.0)),
        RenderLayers::layer(COMPOSE_LAYER),
    ));
    commands.insert_resource(ComposeHandles { scene, material });
}

/// The canvas for this frame: the window, or the virtual webcam's fixed size while it sends.
fn update_canvas(
    window: Single<&Window, With<PrimaryWindow>>,
    session: Res<Session>,
    mut canvas: ResMut<Canvas>,
) {
    let window_size = Vec2::new(window.width(), window.height()).max(Vec2::ONE);
    let new = if session.virtual_camera {
        let size = Vec2::new(virtual_camera::WIDTH as f32, virtual_camera::HEIGHT as f32);
        Canvas {
            size,
            scale: 1.0,
            rect: webcam::fit_rect(window_size, size),
        }
    } else {
        Canvas {
            size: window_size,
            scale: window.scale_factor(),
            rect: Rect::from_corners(Vec2::ZERO, window_size),
        }
    };
    canvas.set_if_neq(new);
}

/// Where the canvas's center is in the world the composition cameras see (origin at the window's
/// center, y up).
pub fn canvas_center(canvas: &Canvas, window: &Window) -> Vec2 {
    let center = canvas.rect.center();
    Vec2::new(
        center.x - window.width() / 2.0,
        window.height() / 2.0 - center.y,
    )
}

/// Keeps the offscreen scene at the canvas's physical size and the quad on the canvas's place in
/// the window.
fn fit_to_canvas(
    window: Single<&Window, With<PrimaryWindow>>,
    canvas: Res<Canvas>,
    handles: Res<ComposeHandles>,
    mut images: ResMut<Assets<Image>>,
    mut camera: Single<&mut RenderTarget, With<MainCamera>>,
    mut quad: Single<&mut Transform, With<ComposeQuad>>,
) {
    let scale = canvas.rect.size().extend(1.0);
    let translation = canvas_center(&canvas, &window).extend(0.0);
    if quad.scale != scale || quad.translation != translation {
        quad.scale = scale;
        quad.translation = translation;
    }
    let physical = (canvas.size * canvas.scale).round().max(Vec2::ONE);
    let (width, height) = (physical.x as u32, physical.y as u32);
    let Some(image) = images.get(&handles.scene) else {
        return;
    };
    let size = image.texture_descriptor.size;
    let scale_factor = canvas.scale;
    let target_ok = matches!(&**camera, RenderTarget::Image(t) if t.scale_factor == scale_factor);
    if size.width == width && size.height == height && target_ok {
        return;
    }
    if let Some(mut image) = images.get_mut(&handles.scene) {
        image.resize(Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        });
    }
    **camera = RenderTarget::Image(ImageRenderTarget {
        handle: handles.scene.clone(),
        scale_factor,
    });
}

/// Smooth value noise that tiles in all three directions, for the smoke volume: random values on a
/// lattice, blended with a quintic curve so no cell shows.
fn noise_texture() -> Image {
    let cells = NOISE_CELLS as usize;
    let mut rng = 0x9E37_79B9_7F4A_7C15_u64;
    let lattice: Vec<f32> = (0..cells.pow(3))
        .map(|_| {
            rng ^= rng >> 12;
            rng ^= rng << 25;
            rng ^= rng >> 27;
            (rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u64 << 24) as f32
        })
        .collect();
    let at = |x: usize, y: usize, z: usize| {
        lattice[x % cells + cells * (y % cells + cells * (z % cells))]
    };
    let fade = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let n = NOISE_SIZE as usize;
    let per_cell = n as f32 / cells as f32;
    let mut data = Vec::with_capacity(n.pow(3));
    for k in 0..n {
        for j in 0..n {
            for i in 0..n {
                let p = Vec3::new(i as f32, j as f32, k as f32) / per_cell;
                let c = p.floor();
                let f = p - c;
                let (x, y, z) = (c.x as usize, c.y as usize, c.z as usize);
                let (u, v, w) = (fade(f.x), fade(f.y), fade(f.z));
                let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
                let face = |z: usize| {
                    lerp(
                        lerp(at(x, y, z), at(x + 1, y, z), u),
                        lerp(at(x, y + 1, z), at(x + 1, y + 1, z), u),
                        v,
                    )
                };
                data.push((lerp(face(z), face(z + 1), w) * 255.0).round() as u8);
            }
        }
    }
    let mut image = Image::new(
        Extent3d {
            width: NOISE_SIZE,
            height: NOISE_SIZE,
            depth_or_array_layers: NOISE_SIZE,
        },
        TextureDimension::D3,
        data,
        TextureFormat::R8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        address_mode_w: ImageAddressMode::Repeat,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        ..default()
    });
    image
}

/// The smoke volume's frame as the camera sees it: where the camera is in it (scene pixels) and
/// the rows of the rotation from camera rays to it (along the keys, up, across).
///
/// The reference points map the scene's plane, standing on the far edge, onto the picture. With
/// the focal length, that map is the plane in 3D: for a pinhole camera looking along z, the
/// columns of `rays × scene_to_camera` are the plane's x and y axes and its origin, up to one
/// common scale, which is fixed by taking a scene pixel as the unit.
///
/// The same map, inverted, gives the frame the 3D notes are traced in (see [`SmokeFrame`]).
///
/// The sides of the reference points are parallel on the picture (see `keydetect`), which no
/// real rectangle standing on the keyboard would show: the plane's own y axis leans. Up is
/// rather the direction across the keys that the picture shows going the way of the sides, in
/// the middle of the keyboard, where the detection measured it.
fn smoke_frame(
    layout: &Layout,
    corners: &webcam::Corners,
    focal: f32,
    aspect: f32,
) -> Option<SmokeFrame> {
    let to_camera = webcam::scene_to_camera(layout, corners)?;
    // Picture uv (0..1, y down) to the direction it is seen in, picture widths per focal length.
    let rays = Mat3::from_cols(
        Vec3::new(1.0 / focal, 0.0, 0.0),
        Vec3::new(0.0, aspect / focal, 0.0),
        Vec3::new(-0.5 / focal, -0.5 * aspect / focal, 1.0),
    );
    let plane = rays * to_camera;
    let (along, down, base) = (plane.x_axis, plane.y_axis, plane.z_axis);
    let line = 0.5 - layout.hit_y / layout.height;
    let left = 0.5 - layout.span_w / layout.width / 2.0;
    // The left end of the far edge, in front of the camera.
    let mut origin = base + along * left + down * line;
    let sign = origin.z.signum();
    origin *= sign;
    let (along, down) = (along * sign, down * sign);
    let pixel = along.length() / layout.width;
    let x = along.try_normalize()?;
    // The rays through a point of the line and a little above it span the plane, through the
    // camera, that holds what the picture shows going the way of the sides there.
    let span = layout.span_w / layout.width;
    let up_at = |t: f32| -> Option<Vec3> {
        let point = origin + along * (span * t);
        let above = point - down * 0.01;
        let up = point.cross(above).cross(x).try_normalize()?;
        Some(if up.dot(above - point) < 0.0 { -up } else { up })
    };
    let up = up_at(0.5)?;
    let across = x.cross(up);
    let eye = -origin;
    let eye = Vec3::new(eye.dot(x), eye.dot(up), eye.dot(across)) / pixel;
    // The scene's own plane, for the 3D notes: a scene pixel along the keys, a scene pixel up (as
    // the flat notes rise), and the plane's normal, as long as the first.
    let right = along / layout.width;
    let rise = -down / layout.height;
    let normal = right.cross(rise).try_normalize()? * right.length();
    let plane = Mat3::from_cols(right, rise, normal);
    if plane.determinant().abs() < 1e-12 {
        return None;
    }
    let to_plane = plane.inverse();
    Some(SmokeFrame {
        eye,
        axes: [x, up, across],
        to_plane,
        plane_eye: to_plane * -origin,
        pixel,
    })
}

/// The volume's frame seen from the camera (see [`smoke_frame`]).
struct SmokeFrame {
    /// Where the camera is, in scene pixels.
    eye: Vec3,
    /// Along the keys (low to high), up, and across the keyboard, in camera space.
    axes: [Vec3; 3],
    /// Camera space to the scene's plane, in scene pixels: along the keys from their left end,
    /// up from the line the way the flat notes rise, and off the plane. The 3D notes are the flat
    /// ones given depth there, so they stand exactly like them.
    to_plane: Mat3,
    /// Where the camera is in that frame.
    plane_eye: Vec3,
    /// Length of a scene pixel along the keys, in camera space.
    pixel: f32,
}

#[allow(clippy::too_many_arguments)]
/// Recomputes the shader parameters each frame (edge fade, background, camera rectangle,
/// homography) and writes them only when they changed or the camera texture was replaced.
fn sync_material(
    settings: Res<Settings>,
    layout: Res<Layout>,
    clear: Res<ClearColor>,
    session: Res<Session>,
    webcam: Res<Webcam>,
    palette: Res<Palette>,
    space: Res<NotesInSpace>,
    canvas: Res<Canvas>,
    handles: Res<ComposeHandles>,
    mut materials: ResMut<Assets<ComposeMaterial>>,
    mut generation: Local<u64>,
) {
    let mut params = ComposeParams {
        settings: Vec4::new(
            layout.edge_fade,
            f32::from(settings.background == Background::Transparent),
            layout.width,
            layout.height,
        ),
        background: Vec4::from_array(LinearRgba::from(clear.0).to_f32_array()),
        ..default()
    };
    if settings.background == Background::Camera {
        let window = Vec2::new(layout.width, layout.height);
        let rect = webcam::fit_rect(window, webcam.size_or(window));
        let to_scene = webcam::camera_to_scene(&layout, &session.camera_points);
        params.camera = Vec4::new(
            1.0,
            settings.camera_brightness,
            f32::from(to_scene.is_some()),
            // The flat flames hang mirrored below the line: the scene shows there in full.
            f32::from(settings.line_effect == LineEffect::Flames),
        );
        params.camera_rect = Vec4::new(
            rect.min.x / window.x,
            rect.min.y / window.y,
            rect.width() / window.x,
            rect.height() / window.y,
        );
        // Mat3 is column-major: row i is (x_axis[i], y_axis[i], z_axis[i]).
        let h = to_scene.unwrap_or_default().transpose();
        params.to_scene_x = h.x_axis.extend(0.0);
        params.to_scene_y = h.y_axis.extend(0.0);
        params.to_scene_w = h.z_axis.extend(0.0);
        params.line = Vec4::new(
            0.5 - layout.hit_y / layout.height,
            (layout.top_y - layout.hit_y) / layout.height,
            0.5 - layout.span_w / layout.width / 2.0,
            layout.span_w / layout.width,
        );
        let picture = webcam.size_or(window);
        let aspect = picture.y / picture.x.max(1.0);
        let focal = session
            .camera_focal
            .unwrap_or(keydetect::DEFAULT_FOCAL as f32);
        let look = settings.smoke;
        // The volume's frame also places the 3D notes.
        if let Some(SmokeFrame {
            eye,
            axes: [x, y, z],
            to_plane,
            plane_eye,
            pixel,
        }) = smoke_frame(&layout, &session.camera_points, focal, aspect)
        {
            let smoke = settings.line_effect == LineEffect::Smoke;
            params.smoke = Vec4::new(
                f32::from(smoke),
                focal,
                aspect,
                0.5 * settings.glow * look.brightness,
            );
            params.smoke_eye = eye.extend(look.density);
            params.smoke_x = x.extend(look.speed);
            params.smoke_y = y.extend(0.0);
            params.smoke_z = z.extend(0.0);
            params.smoke_box = Vec4::new(
                layout.span_w,
                SMOKE_HEIGHT * look.height,
                layout.white_w * SMOKE_DEPTH,
                0.5 - layout.span_w / layout.width / 2.0,
            );
            params.smoke_colors = std::array::from_fn(|i| {
                let t = i as f32 / (SMOKE_COLORS - 1) as f32;
                Vec4::from_array(palette.accent_at(t).to_f32_array())
            });
            let rise = layout.top_y - layout.hit_y;
            params.notes_info = Vec4::new(space.0.len() as f32, 1.0, rise, settings.halo);
            // Mat3 is column-major: row i is (x_axis[i], y_axis[i], z_axis[i]).
            let rows = to_plane.transpose();
            params.notes_plane = [
                rows.x_axis.extend(plane_eye.x),
                rows.y_axis.extend(plane_eye.y),
                rows.z_axis.extend(plane_eye.z),
            ];
            // A screen pixel seen at unit distance, in camera space, over a scene pixel's length:
            // how wide a pixel is on a note, for smooth edges.
            let screen = rect.width() * canvas.scale;
            params.notes_aa = Vec4::new(
                1.0 / (focal * screen.max(1.0) * pixel),
                settings.notes_3d_depth,
                settings.notes_3d_opacity,
                settings.notes_3d_glow_reach,
            );
            for (i, note) in space.0.iter().enumerate() {
                params.notes[2 * i] = note[0];
                params.notes[2 * i + 1] = note[1];
            }
        }
    }
    // A replaced camera texture (new frame size) needs the material's bind group rebuilt.
    let new_texture = webcam.generation != *generation;
    *generation = webcam.generation;
    let Some(current) = materials.get(&handles.material) else {
        return;
    };
    if current.params == params && !new_texture {
        return;
    }
    if let Some(mut material) = materials.get_mut(&handles.material) {
        material.params = params;
    }
}
