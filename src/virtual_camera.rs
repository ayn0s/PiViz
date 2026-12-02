//! Virtual webcams: "PiViz Virtual Camera", the composed picture without the settings panel or the
//! calibration grid, and "PiViz Raw Webcam", the real webcam's own picture passed on, so other
//! software can still use the webcam PiViz holds.
//!
//! For the first, a third camera draws the composition quad, the same one the window shows, into
//! an image of a fixed size. It has no egui context, so the interface stays out of it, and it
//! frames the canvas, which has that size while sending. 30 or 60 times a second the image is
//! read back from the GPU and handed to a writer thread, which converts it for the driver. The
//! second gets a copy of each frame from the capture thread ([`crate::webcam::FrameTap`]).
//!
//! The drivers are PiViz's builds of softcam, a DirectShow webcam (`virtualcam/`):
//! `piviz-vcam.dll` and `piviz-vcam-raw.dll` next to `piviz.exe` (and their `32` variants for
//! 32-bit programs). Windows lists them as webcams once registered, which needs administrator
//! rights once ([`VirtualCamera::install`]). Other systems are not supported yet.

use crate::compose::{COMPOSE_LAYER, Canvas, canvas_center};
use crate::persist::Session;
use crate::webcam::{FrameTap, RgbaFrame, Webcam};
use bevy::camera::visibility::RenderLayers;
use bevy::camera::{ImageRenderTarget, RenderTarget, ScalingMode};
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::prelude::*;
use bevy::render::gpu_readback::{Readback, ReadbackComplete};
use bevy::render::render_resource::{TextureFormat, TextureUsages};
use bevy::window::PrimaryWindow;
#[cfg(windows)]
use crossbeam_channel::RecvTimeoutError;
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Width of the scene webcam's picture.
pub const WIDTH: u32 = 1920;
/// Height of the scene webcam's picture.
pub const HEIGHT: u32 = 1080;
/// Frames per second the scene webcam can send ([`Session::virtual_camera_fps`]).
pub const FPS_CHOICES: [u32; 2] = [30, 60];

/// The scene webcam's frame rate asked by the session, or 60 if it is not one of
/// [`FPS_CHOICES`].
fn scene_fps(session: &Session) -> u32 {
    if FPS_CHOICES.contains(&session.virtual_camera_fps) {
        session.virtual_camera_fps
    } else {
        60
    }
}

/// One of the two virtual webcams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feed {
    /// "PiViz Virtual Camera": the composed picture.
    Scene,
    /// "PiViz Raw Webcam": the real webcam's picture, passed on.
    Raw,
}

impl Feed {
    /// Both webcams.
    pub const ALL: [Feed; 2] = [Feed::Scene, Feed::Raw];

    /// The name other software shows.
    pub fn name(self) -> &'static str {
        match self {
            Feed::Scene => "PiViz Virtual Camera",
            Feed::Raw => "PiViz Raw Webcam",
        }
    }
}

/// State of a virtual webcam, for the panel.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum VirtualCameraStatus {
    /// Not sending.
    #[default]
    Off,
    /// Waiting for the first webcam picture (raw webcam).
    #[cfg_attr(not(windows), allow(dead_code))]
    Waiting,
    /// Ready, but no program reads the webcam: nothing is produced until one does.
    #[cfg_attr(not(windows), allow(dead_code))]
    Ready,
    /// Pictures of this size are being sent.
    #[cfg_attr(not(windows), allow(dead_code))]
    Running {
        /// Picture width.
        width: u32,
        /// Picture height.
        height: u32,
        /// Frames per second; 0 when they come at the webcam's pace (raw webcam).
        fps: u32,
    },
    /// The driver is not registered with Windows yet: see [`VirtualCamera::install`].
    #[cfg_attr(not(windows), allow(dead_code))]
    NotInstalled,
    /// The driver file is not next to `piviz.exe` (its name).
    #[cfg_attr(not(windows), allow(dead_code))]
    DriverMissing(&'static str),
    /// Another PiViz is already sending to it.
    #[cfg_attr(not(windows), allow(dead_code))]
    InUse,
    /// Something failed (system error text).
    #[cfg_attr(not(windows), allow(dead_code))]
    Failed(String),
    /// This system has no supported virtual webcam.
    #[cfg_attr(windows, allow(dead_code))]
    Unsupported,
}

impl VirtualCameraStatus {
    /// Whether pictures are being sent.
    pub fn running(&self) -> bool {
        matches!(self, VirtualCameraStatus::Running { .. })
    }
}

/// The virtual webcams' state, shown in the panel; switched on and off by
/// [`Session::virtual_camera`] and [`Session::raw_camera`].
#[derive(Resource)]
pub struct VirtualCamera {
    /// What the scene webcam's writer thread last reported.
    pub status: VirtualCameraStatus,
    /// What the raw webcam's writer thread last reported.
    pub raw_status: VirtualCameraStatus,
    /// Whether Windows uses this PiViz's own drivers for both webcams (checked at startup and
    /// after [`VirtualCamera::install`]).
    pub installed: bool,
    /// Whether Windows uses drivers from another copy or version of PiViz: the webcams work, but
    /// installing again brings the drivers in line.
    pub outdated: bool,
    /// An installation or removal is waiting for the administrator prompt or running.
    pub installing: bool,
    /// Why the last installation or removal failed.
    pub install_error: Option<String>,
    /// For [`VirtualCamera::install`] to report back.
    reports: Sender<Report>,
}

impl VirtualCamera {
    /// Registers both drivers with Windows (`remove`: unregisters them). Shows the administrator
    /// prompt; the result comes back a few seconds later.
    pub fn install(&mut self, remove: bool) {
        if self.installing {
            return;
        }
        self.installing = true;
        self.install_error = None;
        let reports = self.reports.clone();
        let spawned = std::thread::Builder::new()
            .name("virtual-camera-install".into())
            .spawn(move || {
                let _ = reports.send(Report::Installed(driver::register(remove)));
            });
        if spawned.is_err() {
            self.installing = false;
        }
    }
}

/// Whether Windows uses this PiViz's own drivers, for both webcams.
fn all_current() -> bool {
    Feed::ALL.into_iter().all(driver::current)
}

/// Whether Windows knows a driver that is not this PiViz's (another copy or version).
fn any_outdated() -> bool {
    Feed::ALL
        .into_iter()
        .any(|feed| driver::registered(feed) && !driver::current(feed))
}

/// What the threads report.
enum Report {
    /// A writer thread's state.
    Status(Feed, VirtualCameraStatus),
    /// An installation or removal ended: an error text if it failed.
    Installed(Result<(), String>),
}

/// The camera drawing the clean picture.
#[derive(Component)]
struct OutputCamera;

/// The entity reading the clean picture back from the GPU.
#[derive(Component)]
struct OutputReadback;

/// The output image and the links to the writer threads.
#[derive(Resource)]
struct Output {
    /// What [`OutputCamera`] draws into.
    image: Handle<Image>,
    /// Frames for the scene writer while it runs; dropping it stops the thread.
    frames: Option<Sender<Vec<u8>>>,
    /// Frames per second of the running scene writer.
    fps: u32,
    /// Whether a program reads the scene webcam (set by its writer): the picture is only read
    /// back from the GPU then.
    scene_read: Arc<AtomicBool>,
    /// Whether the raw writer runs (its frames come through the webcam's tap).
    raw: bool,
    /// For the writer threads to report their state.
    reports_tx: Sender<Report>,
    /// Reports from the writer and installation threads.
    reports_rx: Receiver<Report>,
    /// When the next scene frame is due, in seconds since startup.
    next: f64,
}

/// The clean output camera, its readback, the writer threads and the driver installation.
pub struct VirtualCameraPlugin;

impl Plugin for VirtualCameraPlugin {
    fn build(&self, app: &mut App) {
        let (reports_tx, reports_rx) = unbounded();
        app.insert_resource(VirtualCamera {
            status: VirtualCameraStatus::Off,
            raw_status: VirtualCameraStatus::Off,
            installed: all_current(),
            outdated: any_outdated(),
            installing: false,
            install_error: None,
            reports: reports_tx.clone(),
        })
        .add_systems(
            Startup,
            move |commands: Commands, images: ResMut<Assets<Image>>| {
                setup(commands, images, reports_tx.clone(), reports_rx.clone());
            },
        )
        .add_systems(Update, (run_writers, schedule_frame).chain());
    }
}

/// Creates the output image, the camera drawing into it (inactive until needed) and the readback
/// entity.
fn setup(
    mut commands: Commands,
    mut images: ResMut<Assets<Image>>,
    reports_tx: Sender<Report>,
    reports_rx: Receiver<Report>,
) {
    let mut image = Image::new_target_texture(WIDTH, HEIGHT, TextureFormat::Rgba8UnormSrgb, None);
    image.texture_descriptor.usage |= TextureUsages::COPY_SRC;
    image.data = None;
    let image = images.add(image);

    commands.spawn((
        OutputCamera,
        Camera2d,
        Camera {
            // After the scene camera (0), which renders the scene this one composes.
            order: 2,
            is_active: false,
            clear_color: ClearColorConfig::Custom(Color::BLACK),
            ..default()
        },
        RenderTarget::Image(ImageRenderTarget {
            handle: image.clone(),
            scale_factor: 1.0,
        }),
        Tonemapping::None,
        DebandDither::Disabled,
        Msaa::Off,
        RenderLayers::layer(COMPOSE_LAYER),
    ));
    commands.spawn(OutputReadback).observe(send_frame);

    commands.insert_resource(Output {
        image,
        frames: None,
        fps: 0,
        scene_read: Arc::default(),
        raw: false,
        reports_tx,
        reports_rx,
        next: 0.0,
    });
}

/// Starts or stops the writer threads to match the session, and takes in the threads' reports.
fn run_writers(
    session: Res<Session>,
    webcam: Res<Webcam>,
    mut output: ResMut<Output>,
    mut camera: ResMut<VirtualCamera>,
) {
    let output = &mut *output;
    let set_tap = |sender: Option<Sender<RgbaFrame>>| {
        webcam.tap.wanted.store(false, Ordering::Relaxed);
        if let Ok(mut tap) = webcam.tap.sender.lock() {
            *tap = sender;
        }
    };
    for report in output.reports_rx.try_iter() {
        match report {
            // A late report from a thread already told to stop must not bring the status back.
            Report::Status(Feed::Scene, status) if output.frames.is_some() => {
                camera.status = status;
            }
            Report::Status(Feed::Raw, status) if output.raw => camera.raw_status = status,
            Report::Status(..) => {}
            Report::Installed(result) => {
                camera.installing = false;
                camera.install_error = result.err();
                camera.installed = all_current();
                camera.outdated = any_outdated();
                // Start again, now that the drivers are (or are no longer) there.
                output.frames = None;
                set_tap(None);
                output.raw = false;
            }
        }
    }
    // A new frame rate needs a new sender: the driver takes it at creation.
    let fps = scene_fps(&session);
    if output.frames.is_some() && output.fps != fps {
        output.frames = None;
    }
    match (session.virtual_camera, output.frames.is_some()) {
        (true, false) => {
            let (frames_tx, frames_rx) = bounded(2);
            output.frames = Some(frames_tx);
            output.fps = fps;
            output.scene_read = Arc::default();
            let read = output.scene_read.clone();
            spawn_writer(Feed::Scene, output.reports_tx.clone(), move |report| {
                scene_writer(&frames_rx, fps, &read, report);
            });
        }
        (false, true) => output.frames = None,
        _ => {}
    }
    match (session.raw_camera, output.raw) {
        (true, false) => {
            let (frames_tx, frames_rx) = bounded(2);
            set_tap(Some(frames_tx));
            output.raw = true;
            let tap = webcam.tap.clone();
            spawn_writer(Feed::Raw, output.reports_tx.clone(), move |report| {
                raw_writer(&frames_rx, &tap, report);
            });
        }
        (false, true) => {
            set_tap(None);
            output.raw = false;
        }
        _ => {}
    }
    if !session.virtual_camera {
        camera.status = VirtualCameraStatus::Off;
    }
    if !session.raw_camera {
        camera.raw_status = VirtualCameraStatus::Off;
    }
}

/// Renders and reads back the clean picture on the frames that are due, at the scene webcam's
/// frame rate, and nothing on the others. The output camera frames exactly the canvas, which has the
/// output's size while sending: the picture fills it, whatever the window does.
#[allow(clippy::too_many_arguments)]
fn schedule_frame(
    mut commands: Commands,
    time: Res<Time<Real>>,
    window: Single<&Window, With<PrimaryWindow>>,
    canvas: Res<Canvas>,
    camera: Res<VirtualCamera>,
    mut output: ResMut<Output>,
    mut camera_entity: Single<(&mut Camera, &mut Projection, &mut Transform), With<OutputCamera>>,
    readback: Single<Entity, With<OutputReadback>>,
) {
    let now = time.elapsed_secs_f64();
    let interval = 1.0 / f64::from(output.fps.max(1));
    // Half a frame of slack: at 60 fps on a 60 Hz display, a frame drawn a hair early must not
    // be skipped.
    let due = output.frames.is_some()
        && camera.status.running()
        && output.scene_read.load(Ordering::Relaxed)
        && now + interval / 2.0 >= output.next;
    let (cam, projection, transform) = &mut *camera_entity;
    if cam.is_active != due {
        cam.is_active = due;
    }
    if !due {
        commands.entity(*readback).remove::<Readback>();
        return;
    }
    // Catch up after a stall without bursting.
    output.next = (output.next + interval).max(now);

    let size = canvas.rect.size();
    let framed = matches!(
        &**projection,
        Projection::Orthographic(OrthographicProjection {
            scaling_mode: ScalingMode::Fixed { width, height },
            ..
        }) if *width == size.x && *height == size.y
    );
    if !framed {
        **projection = Projection::Orthographic(OrthographicProjection {
            scaling_mode: ScalingMode::Fixed {
                width: size.x,
                height: size.y,
            },
            ..OrthographicProjection::default_2d()
        });
    }
    let center = canvas_center(&canvas, &window).extend(transform.translation.z);
    if transform.translation != center {
        transform.translation = center;
    }
    commands
        .entity(*readback)
        .insert(Readback::texture(output.image.clone()));
}

/// Hands a frame read back from the GPU to the scene writer, dropping it if the thread is behind.
fn send_frame(mut event: On<ReadbackComplete>, output: Res<Output>) {
    if let Some(frames) = &output.frames {
        let _ = frames.try_send(std::mem::take(&mut event.data));
    }
}

/// Starts a writer thread for `feed`; `run` gets the function to report its state with.
fn spawn_writer(
    feed: Feed,
    reports: Sender<Report>,
    run: impl FnOnce(&dyn Fn(VirtualCameraStatus)) + Send + 'static,
) {
    let spawned = std::thread::Builder::new()
        .name(format!("virtual-camera-{feed:?}").to_lowercase())
        .spawn(move || {
            run(&|status| {
                let _ = reports.send(Report::Status(feed, status));
            });
        });
    if let Err(e) = spawned {
        error!("cannot spawn the virtual camera thread: {e}");
    }
}

/// How often the writers look whether a program reads their webcam, when no frame comes.
#[cfg_attr(not(windows), allow(dead_code))]
const READ_POLL: Duration = Duration::from_millis(250);

#[cfg(windows)]
/// Publishes the composed pictures (GPU readbacks), `fps` a second, until `frames` is closed;
/// tells the main thread through `read` whether a program reads them, so it only reads the
/// picture back from the GPU then.
fn scene_writer(
    frames: &Receiver<Vec<u8>>,
    fps: u32,
    read: &AtomicBool,
    report: &dyn Fn(VirtualCameraStatus),
) {
    let camera = match driver::Camera::open(Feed::Scene, WIDTH, HEIGHT, fps) {
        Ok(camera) => camera,
        Err(status) => {
            report(status);
            return;
        }
    };
    let mut watch = driver::ReadWatch::new(Feed::Scene);
    let mut reported = None;
    let stride = (WIDTH as usize * 4).div_ceil(256) * 256;
    let mut bgr = vec![0u8; (WIDTH * HEIGHT * 3) as usize];
    loop {
        let reading = watch.reading(&camera);
        read.store(reading, Ordering::Relaxed);
        if reported != Some(reading) {
            reported = Some(reading);
            report(if reading {
                VirtualCameraStatus::Running {
                    width: WIDTH,
                    height: HEIGHT,
                    fps,
                }
            } else {
                VirtualCameraStatus::Ready
            });
        }
        match frames.recv_timeout(READ_POLL) {
            Ok(rgba) => {
                if reading && rgba_to_bgr(&rgba, stride, WIDTH, HEIGHT, &mut bgr) {
                    camera.send(&bgr);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[cfg(windows)]
/// Passes the webcam's pictures on until `frames` is closed, at their own size and rate (cut to
/// multiples of 4, as the driver needs); a new size reopens the driver. Asks the capture thread
/// (`tap`) for copies only to open the driver, then while a program reads the webcam.
fn raw_writer(frames: &Receiver<RgbaFrame>, tap: &FrameTap, report: &dyn Fn(VirtualCameraStatus)) {
    report(VirtualCameraStatus::Waiting);
    let mut camera: Option<(driver::Camera, u32, u32)> = None;
    let mut watch = driver::ReadWatch::new(Feed::Raw);
    let mut reported = None;
    let mut bgr = Vec::new();
    loop {
        let reading = camera
            .as_ref()
            .is_some_and(|(camera, ..)| watch.reading(camera));
        tap.wanted
            .store(camera.is_none() || reading, Ordering::Relaxed);
        if let Some((_, width, height)) = camera
            && reported != Some(reading)
        {
            reported = Some(reading);
            report(if reading {
                VirtualCameraStatus::Running {
                    width,
                    height,
                    fps: 0,
                }
            } else {
                VirtualCameraStatus::Ready
            });
        }
        let frame = match frames.recv_timeout(READ_POLL) {
            Ok(frame) => frame,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let (width, height) = (frame.width & !3, frame.height & !3);
        if width == 0 || height == 0 {
            continue;
        }
        if camera
            .as_ref()
            .is_none_or(|c| (c.1, c.2) != (width, height))
        {
            // The old sender must be gone before the new one opens.
            drop(camera.take());
            // 0 fps: no pacing, each picture goes out as it comes.
            match driver::Camera::open(Feed::Raw, width, height, 0) {
                Ok(opened) => camera = Some((opened, width, height)),
                Err(status) => {
                    report(status);
                    return;
                }
            }
            bgr.resize((width * height * 3) as usize, 0);
            reported = None;
        }
        if reading
            && let Some((camera, ..)) = &camera
            && rgba_to_bgr(
                &frame.data,
                frame.width as usize * 4,
                width,
                height,
                &mut bgr,
            )
        {
            camera.send(&bgr);
        }
    }
    tap.wanted.store(false, Ordering::Relaxed);
}

#[cfg(not(windows))]
/// No virtual webcam on this system yet.
fn scene_writer(
    _frames: &Receiver<Vec<u8>>,
    _fps: u32,
    _read: &AtomicBool,
    report: &dyn Fn(VirtualCameraStatus),
) {
    report(VirtualCameraStatus::Unsupported);
}

#[cfg(not(windows))]
/// No virtual webcam on this system yet.
fn raw_writer(
    _frames: &Receiver<RgbaFrame>,
    _tap: &FrameTap,
    report: &dyn Fn(VirtualCameraStatus),
) {
    report(VirtualCameraStatus::Unsupported);
}

/// Converts the top-left `width`×`height` of an RGBA8 picture whose rows are `stride` bytes apart
/// (GPU readbacks pad them to 256 bytes) to packed 24-bit BGR, top row first, as the driver takes
/// it. Transparent pixels come out black, as over a black background (the composition is
/// premultiplied). Returns false if `rgba` is too short.
#[cfg_attr(not(windows), allow(dead_code))]
fn rgba_to_bgr(rgba: &[u8], stride: usize, width: u32, height: u32, bgr: &mut [u8]) -> bool {
    let (w, h) = (width as usize, height as usize);
    if h == 0 || stride < w * 4 || rgba.len() < stride * (h - 1) + w * 4 || bgr.len() < w * h * 3 {
        return false;
    }
    for (row, out) in rgba.chunks(stride).zip(bgr.chunks_exact_mut(w * 3)) {
        for (p, o) in row[..w * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(out.as_chunks_mut::<3>().0)
        {
            o.copy_from_slice(&[p[2], p[1], p[0]]);
        }
    }
    true
}

#[cfg(windows)]
/// The drivers, `piviz-vcam.dll` and `piviz-vcam-raw.dll`: loaded at run time (PiViz runs without
/// them), and registered with Windows through `regsvr32`.
mod driver {
    use super::{Feed, VirtualCameraStatus};
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_SUCCESS, FreeLibrary, HANDLE, HMODULE,
    };
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::System::Memory::{
        FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CLASSES_ROOT, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegGetValueW, RegOpenKeyExW,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, INFINITE, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows_sys::core::w;

    /// `scCreateCamera`: a sender for `width`×`height` pictures at `framerate`, or null.
    type CreateCamera = unsafe extern "C" fn(i32, i32, f32) -> *mut c_void;
    /// `scSendFrame`: publishes a packed BGR picture, then waits for the next frame time.
    type SendFrame = unsafe extern "C" fn(*mut c_void, *const c_void);
    /// `scDeleteCamera`.
    type DeleteCamera = unsafe extern "C" fn(*mut c_void);
    /// `scIsConnected`: whether a program has the webcam open (reading or not).
    type IsConnected = unsafe extern "C" fn(*mut c_void) -> bool;

    /// The 64-bit driver of `feed`, next to `piviz.exe`.
    fn dll(feed: Feed) -> &'static str {
        match feed {
            Feed::Scene => "piviz-vcam.dll",
            Feed::Raw => "piviz-vcam-raw.dll",
        }
    }

    /// The 32-bit driver of `feed`, for 32-bit programs.
    fn dll32(feed: Feed) -> &'static str {
        match feed {
            Feed::Scene => "piviz-vcam32.dll",
            Feed::Raw => "piviz-vcam-raw32.dll",
        }
    }

    /// Registry key of `feed`'s driver: its CLSID, set in
    /// `virtualcam/softcam/src/softcam/softcam.cpp`.
    fn key(feed: Feed) -> *const u16 {
        match feed {
            Feed::Scene => w!("CLSID\\{4E85D5C2-1B15-470B-8B59-14BF90A1C22D}\\InprocServer32"),
            Feed::Raw => w!("CLSID\\{F22A11E5-92A6-4555-884F-9CA4C3DF6AC4}\\InprocServer32"),
        }
    }

    /// Where a driver file is: next to `piviz.exe`.
    fn path(name: &str) -> Option<PathBuf> {
        Some(std::env::current_exe().ok()?.parent()?.join(name))
    }

    /// A null-terminated UTF-16 copy of `s`, for Windows.
    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain([0]).collect()
    }

    /// The driver file Windows uses for `feed`, if any.
    fn registered_path(feed: Feed) -> Option<PathBuf> {
        let mut buffer = vec![0u16; 1024];
        let mut bytes = (buffer.len() * 2) as u32;
        // SAFETY: the key name is null-terminated; the buffer holds `bytes` bytes.
        let result = unsafe {
            RegGetValueW(
                HKEY_CLASSES_ROOT,
                key(feed),
                std::ptr::null(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if result != ERROR_SUCCESS {
            return None;
        }
        let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        Some(PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
    }

    /// Whether Windows uses this PiViz's own driver for `feed`: the very same file content.
    pub fn current(feed: Feed) -> bool {
        let (Some(registered), Some(own)) = (registered_path(feed), path(dll(feed))) else {
            return false;
        };
        matches!((std::fs::read(registered), std::fs::read(own)), (Ok(a), Ok(b)) if a == b)
    }

    /// Whether Windows knows `feed`'s driver.
    pub fn registered(feed: Feed) -> bool {
        let mut key_handle: HKEY = std::ptr::null_mut();
        // SAFETY: valid null-terminated key name and output pointer.
        let found =
            unsafe { RegOpenKeyExW(HKEY_CLASSES_ROOT, key(feed), 0, KEY_READ, &mut key_handle) }
                == ERROR_SUCCESS;
        if found {
            // SAFETY: `key_handle` was just opened.
            unsafe { RegCloseKey(key_handle) };
        }
        found
    }

    /// Registers every driver found next to `piviz.exe` (`remove`: unregisters them) with
    /// `regsvr32`, as administrator: shows the Windows prompt once, then waits for the end.
    pub fn register(remove: bool) -> Result<(), String> {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let flags = if remove { "/s /u" } else { "/s" };
        let mut commands = Vec::new();
        for feed in Feed::ALL {
            for (name, system) in [(dll(feed), "System32"), (dll32(feed), "SysWOW64")] {
                if let Some(file) = path(name).filter(|p| p.exists()) {
                    commands.push(format!(
                        r#""{root}\{system}\regsvr32.exe" {flags} "{}""#,
                        file.display()
                    ));
                }
            }
        }
        if commands.is_empty() {
            return Err("piviz-vcam.dll not found".into());
        }
        // `cmd /c "…"` drops the outer quotes and runs the rest as written.
        let parameters = wide(format!(r#"/c "{}""#, commands.join(" & ")).as_ref());
        let file = wide("cmd.exe".as_ref());
        let verb = wide("runas".as_ref());
        // SAFETY: zero is a valid SHELLEXECUTEINFOW; the strings outlive the call.
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = parameters.as_ptr();
        info.nShow = SW_HIDE;
        // SAFETY: `info` is filled as documented.
        if unsafe { ShellExecuteExW(&mut info) } == 0 {
            // Also when the prompt is declined.
            return Err(std::io::Error::last_os_error().to_string());
        }
        if info.hProcess.is_null() {
            return Ok(());
        }
        let mut code = 0u32;
        // SAFETY: `hProcess` is ours to wait on and close.
        unsafe {
            WaitForSingleObject(info.hProcess, INFINITE);
            GetExitCodeProcess(info.hProcess, &mut code);
            CloseHandle(info.hProcess);
        }
        if code == 0 {
            Ok(())
        } else {
            Err(format!("regsvr32: code {code}"))
        }
    }

    /// Whether a program reads `feed`'s webcam. Receivers record their protocol version in the
    /// shared header, which keeps the lowest: with none connected, nobody reads; with only
    /// PiViz's (version 3), they count the frames they ask for in `<name>/Reading`, and someone
    /// reads while that count moves; with an older one (a program that loaded an older driver),
    /// it may read without counting, so frames always go.
    pub struct ReadWatch {
        /// Name of the shared header, null-terminated.
        header: Vec<u16>,
        /// Name of the shared count, null-terminated.
        name: Vec<u16>,
        /// The mapping and the count in it, once a reader created it.
        view: Option<(HANDLE, *const i64)>,
        /// The count last seen.
        last: i64,
        /// When the count last moved.
        moved: Option<Instant>,
    }

    impl ReadWatch {
        /// Watches `feed`'s webcam.
        pub fn new(feed: Feed) -> Self {
            Self {
                header: wide(format!("{}/SharedMemory", feed.name()).as_ref()),
                name: wide(format!("{}/Reading", feed.name()).as_ref()),
                view: None,
                last: 0,
                moved: None,
            }
        }

        /// Whether a program reads `camera`'s pictures: see [`ReadWatch`]. Counting readers ask
        /// at least twice a second, even while no frame comes.
        pub fn reading(&mut self, camera: &Camera) -> bool {
            if !camera.connected() {
                return false;
            }
            let counting = self.lowest_version().is_some_and(|v| v >= 3);
            if counting { self.count_moved() } else { true }
        }

        /// The lowest protocol version among the connected receivers, from the shared header.
        fn lowest_version(&self) -> Option<u8> {
            // SAFETY: a valid null-terminated name.
            let mapping = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, self.header.as_ptr()) };
            if mapping.is_null() {
                return None;
            }
            // SAFETY: `mapping` is open; the header is more than 16 bytes.
            let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 16) };
            let version = (!view.Value.is_null()).then(|| {
                // SAFETY: the version is byte 13 of softcam's header (FrameBuffer.cpp).
                let version = unsafe { view.Value.cast::<u8>().add(13).read_volatile() };
                // SAFETY: mapped above.
                unsafe { UnmapViewOfFile(view) };
                version
            });
            // SAFETY: opened above.
            unsafe { CloseHandle(mapping) };
            version
        }

        /// Whether the count of frames read moved within the last second.
        fn count_moved(&mut self) -> bool {
            if self.view.is_none() {
                // SAFETY: a valid null-terminated name.
                let mapping = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, self.name.as_ptr()) };
                if !mapping.is_null() {
                    // SAFETY: `mapping` is open; the count is its first 8 bytes.
                    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 8) };
                    if view.Value.is_null() {
                        // SAFETY: opened above.
                        unsafe { CloseHandle(mapping) };
                    } else {
                        self.view = Some((mapping, view.Value.cast()));
                    }
                }
            }
            if let Some((_, count)) = self.view {
                // SAFETY: mapped above; readers only increment it.
                let now = unsafe { count.read_volatile() };
                if now != self.last {
                    self.last = now;
                    self.moved = Some(Instant::now());
                }
            }
            self.moved
                .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
        }
    }

    impl Drop for ReadWatch {
        /// Releases the shared count.
        fn drop(&mut self) {
            if let Some((mapping, count)) = self.view.take() {
                // SAFETY: mapped and opened in `reading`, released once.
                unsafe {
                    UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                        Value: count.cast_mut().cast(),
                    });
                    CloseHandle(mapping);
                }
            }
        }
    }

    /// A driver, loaded, with a sender open.
    pub struct Camera {
        /// The loaded driver.
        library: HMODULE,
        /// The sender, from `scCreateCamera`.
        handle: *mut c_void,
        /// `scSendFrame`.
        send: SendFrame,
        /// `scDeleteCamera`.
        delete: DeleteCamera,
        /// `scIsConnected`.
        is_connected: IsConnected,
    }

    impl Camera {
        /// Loads `feed`'s driver and opens a sender for `width`×`height` pictures at `fps` (0: no
        /// pacing).
        pub fn open(
            feed: Feed,
            width: u32,
            height: u32,
            fps: u32,
        ) -> Result<Self, VirtualCameraStatus> {
            if !registered(feed) {
                return Err(VirtualCameraStatus::NotInstalled);
            }
            let Some(file) = path(dll(feed)).filter(|p| p.exists()) else {
                return Err(VirtualCameraStatus::DriverMissing(dll(feed)));
            };
            let failed =
                || VirtualCameraStatus::Failed(std::io::Error::last_os_error().to_string());
            // SAFETY: a valid null-terminated path; the library's DllMain is softcam's.
            let library = unsafe { LoadLibraryW(wide(file.as_os_str()).as_ptr()) };
            if library.is_null() {
                return Err(failed());
            }
            // SAFETY: the names are null-terminated.
            let functions = unsafe {
                (
                    GetProcAddress(library, c"scCreateCamera".as_ptr().cast()),
                    GetProcAddress(library, c"scSendFrame".as_ptr().cast()),
                    GetProcAddress(library, c"scDeleteCamera".as_ptr().cast()),
                    GetProcAddress(library, c"scIsConnected".as_ptr().cast()),
                )
            };
            let (Some(create), Some(send), Some(delete), Some(is_connected)) = functions else {
                let error = failed();
                // SAFETY: loaded above, nothing from it is kept.
                unsafe { FreeLibrary(library) };
                return Err(error);
            };
            /// What `GetProcAddress` returns.
            type Proc = unsafe extern "system" fn() -> isize;
            // SAFETY: the types match softcam.h (__cdecl is the C calling convention on x64).
            let (create, send, delete, is_connected) = unsafe {
                (
                    std::mem::transmute::<Proc, CreateCamera>(create),
                    std::mem::transmute::<Proc, SendFrame>(send),
                    std::mem::transmute::<Proc, DeleteCamera>(delete),
                    std::mem::transmute::<Proc, IsConnected>(is_connected),
                )
            };
            // SAFETY: positive multiples of 4, as softcam requires (callers ensure it).
            let handle = unsafe { create(width as i32, height as i32, fps as f32) };
            if handle.is_null() {
                // SAFETY: loaded above, nothing from it is kept.
                unsafe { FreeLibrary(library) };
                return Err(VirtualCameraStatus::InUse);
            }
            Ok(Self {
                library,
                handle,
                send,
                delete,
                is_connected,
            })
        }

        /// Whether a program has the webcam open (reading or not).
        pub fn connected(&self) -> bool {
            // SAFETY: `handle` is open.
            unsafe { (self.is_connected)(self.handle) }
        }

        /// Publishes a packed BGR picture of the size given to [`Camera::open`]; waits until the
        /// next frame time, if paced.
        pub fn send(&self, bgr: &[u8]) {
            // SAFETY: `handle` is open and `bgr` holds a whole picture (checked by the caller).
            unsafe { (self.send)(self.handle, bgr.as_ptr().cast()) };
        }
    }

    impl Drop for Camera {
        /// Closes the sender, then unloads the driver.
        fn drop(&mut self) {
            // SAFETY: opened in `open`, closed once.
            unsafe {
                (self.delete)(self.handle);
                FreeLibrary(self.library);
            }
        }
    }
}

#[cfg(not(windows))]
/// No driver on this system.
mod driver {
    use super::Feed;

    /// Never installed.
    pub fn registered(_feed: Feed) -> bool {
        false
    }

    /// Never installed.
    pub fn current(_feed: Feed) -> bool {
        false
    }

    /// Nothing to install.
    pub fn register(_remove: bool) -> Result<(), String> {
        Err("not supported on this system".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_padded_rgba_to_packed_bgr() {
        let (w, h) = (2u32, 2u32);
        // Rows of 8 bytes, padded to 256.
        let mut rgba = vec![0u8; 256 + 8];
        rgba[0..8].copy_from_slice(&[255, 0, 0, 255, 0, 255, 0, 255]);
        rgba[256..264].copy_from_slice(&[0, 0, 255, 255, 10, 20, 30, 0]);
        let mut bgr = vec![0u8; 12];
        assert!(rgba_to_bgr(&rgba, 256, w, h, &mut bgr));
        assert_eq!(bgr, [0, 0, 255, 0, 255, 0, 255, 0, 0, 30, 20, 10]);
        assert!(!rgba_to_bgr(&rgba[..100], 256, w, h, &mut bgr));
    }

    #[test]
    fn keeps_the_top_left_of_a_larger_picture() {
        // 3×2 packed picture, cut to 2×1: the third column and second row are dropped.
        let rgba: Vec<u8> = (0..24).collect();
        let mut bgr = vec![0u8; 6];
        assert!(rgba_to_bgr(&rgba, 12, 2, 1, &mut bgr));
        assert_eq!(bgr, [2, 1, 0, 6, 5, 4]);
    }
}
