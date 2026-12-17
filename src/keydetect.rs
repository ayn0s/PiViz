//! Automatic placement of the camera reference points from one camera frame.
//!
//! The black keys are the easiest thing to recognize in a picture of a keyboard: dark, elongated,
//! all the same size, in one row, grouped by two and three. The detection:
//!
//! 1. shrinks the frame to a small grayscale image and marks the pixels much darker than their
//!    neighborhood (adaptive threshold, so uneven lighting does not matter);
//! 2. keeps the dark pixels lying in a run about as wide as a black key, measured along the
//!    keyboard: thinner runs are the gaps between white keys, longer ones the panel behind the
//!    keys, the piano's body or a hand. The keyboard may be turned any way in the picture, so
//!    this is tried in several directions, then again along the row of keys found;
//! 3. groups those pixels into blobs, keeps the elongated, filled ones, and finds the largest
//!    row of similar blobs (every pair of blobs proposes a row, the one with the most blobs on it
//!    wins): the black keys;
//! 4. tells the far side of the keyboard (beyond the far end of a black key lies the dark panel,
//!    beyond its near end a white key), hence which way the notes go up;
//! 5. names the keys from the gaps between them (C# D# _ F# G# A# _) by fitting the black keys of
//!    an 88-key piano, seen in perspective, to their positions along the far edge;
//! 6. tells the octave from where the white keys stop, when an end of the keyboard is filmed
//!    (otherwise the keys are assumed centered; [`Detection::shift`] corrects it by hand);
//! 7. extends the fit to both ends of the 88 keys (points 3 and 4, even off the picture) and puts
//!    points 1 and 2 straight up above them, high enough for the scene to fill the picture, on
//!    the line toward the far edge's vanishing point. Straight up is perpendicular to the keyboard:
//!    the far edge and the black keys are two perpendicular directions on it, and where each
//!    vanishes in the picture tells the camera's focal length, hence the 3D direction of both and
//!    the one perpendicular to them (see [`vertical`]). When the picture does not tell it, points
//!    1 and 2 keep the direction of the current ones.

use crate::homography;
use crate::keyboard::Layout;
use crate::shared::{FIRST_KEY, LAST_KEY, is_black};
use crate::webcam::Corners;
use bevy::math::{DMat3, DVec2, DVec3, Mat3, Vec2};
use std::f32::consts::PI;
use std::ops::Range;
use std::sync::LazyLock;

/// Width of the grayscale image the detection works on: enough for the black keys, and fast.
const WORK_WIDTH: usize = 640;
/// With fewer black keys than this, the 2-3 pattern cannot be told reliably.
const MIN_KEYS: usize = 8;
/// Black keys of an 88-key piano.
const BLACK_KEYS: usize = 36;
/// Black keys in an octave.
const BLACKS_PER_OCTAVE: usize = 5;
/// White keys of an 88-key piano: the reference points span them.
const WHITE_KEYS: f32 = 52.0;
/// Directions tried for the keyboard, over a half turn.
const DIRECTIONS: usize = 12;
/// A pixel is dark below this fraction of its neighborhood's mean brightness...
const DARK_RATIO: f32 = 0.72;
/// ...and at least this much below it (0..255), so flat dark areas stay out.
const DARK_MARGIN: f32 = 20.0;
/// Narrowest dark run kept, in work pixels: thinner ones are gaps between white keys.
const MIN_RUN: usize = 3;
/// Blobs kept for the row search, the most elongated first (the search is cubic).
const MAX_BLOBS: usize = 250;
/// Largest error of the key positions fit accepted, in typical gaps between black keys.
const MAX_FIT_ERROR: f32 = 0.22;
/// Height of points 1 and 2 above the far edge, in white keys, when no height makes the scene
/// fill the picture.
const DEFAULT_HEIGHT: f32 = 5.0;
/// Blobs that may be left out at each end of the row of keys.
const MAX_SKIP: usize = 2;
/// Focal length assumed when the picture does not tell it, in picture widths: a common webcam,
/// about 60° across.
pub const DEFAULT_FOCAL: f64 = 0.85;
/// Focal lengths believed from the picture, in picture widths: about 90° to 22° across.
const FOCAL_RANGE: (f64, f64) = (0.5, 2.5);

/// Why no keyboard was found.
#[derive(Clone, Debug, PartialEq)]
pub enum DetectError {
    /// No camera frame to look at.
    FrameMissing,
    /// Fewer black keys found than needed (how many).
    TooFewKeys(usize),
    /// Dark shapes in a row, but not spaced like black keys.
    NotAKeyboard,
}

/// A keyboard found in a camera frame.
///
/// The keys found fix the far edge; points 1 and 2 above it are rebuilt from the current
/// reference points (the direction and height of their sides) each time the keys are moved or
/// relabeled, so tilting, stretching or dragging the points by hand is kept.
#[derive(Clone, Debug)]
pub struct Detection {
    /// The reference points found (camera image, 0..1, origin top-left).
    pub corners: Corners,
    /// Far ends of the black keys found, in the same coordinates (to show them).
    pub keys: Vec<Vec2>,
    /// Index of the first key found among the 36 black keys of an 88-key piano.
    first: usize,
    /// Positions of the far ends along the far edge, in work pixels, from low to high notes.
    along: Vec<f32>,
    /// A point of the far edge, in work pixels.
    origin: Vec2,
    /// Direction of the far edge, from low to high notes.
    direction: Vec2,
    /// Work pixels to image coordinates (0..1).
    scale: Vec2,
    /// Whether keys were placed by hand: every key is then trusted, none is left out as a misread.
    manual: bool,
    /// The camera's focal length, in picture widths, when the keys told it (see [`vertical`]).
    pub focal: Option<f32>,
}

impl Detection {
    /// The index of the first key found if the keys found were `octaves` octaves higher, when the
    /// piano has room for that.
    fn shifted(&self, octaves: i32) -> Option<usize> {
        let first = self
            .first
            .checked_add_signed(octaves as isize * BLACKS_PER_OCTAVE as isize)?;
        (first + self.along.len() <= BLACK_KEYS).then_some(first)
    }

    /// Whether the keys found can be moved by `octaves` octaves.
    pub fn can_shift(&self, octaves: i32) -> bool {
        self.shifted(octaves)
            .and_then(|first| self.edge(first))
            .is_some()
    }

    /// Takes the keys found for `octaves` octaves higher (lower when negative) and returns the
    /// reference points for that, points 1 and 2 placed like in `current`. `None`, and nothing
    /// changes, when the piano has no room.
    pub fn shift(&mut self, octaves: i32, current: &Corners) -> Option<Corners> {
        let first = self.shifted(octaves)?;
        let (rise, height) = self.shape(current)?;
        let corners = self.place(&self.edge(first)?, rise, height);
        self.first = first;
        Some(corners)
    }

    /// Moves the far end of the key `index` (among [`Detection::keys`]) to `position` (picture,
    /// 0..1) and returns the reference points fitted to the keys again, points 1 and 2 placed
    /// like in `current`. From then on every key is trusted, including those the fit used to
    /// leave out.
    pub fn move_key(&mut self, index: usize, position: Vec2, current: &Corners) -> Option<Corners> {
        let (rise, height) = self.shape(current)?;
        *self.keys.get_mut(index)? = position;
        self.manual = true;
        let points: Vec<Vec2> = self.keys.iter().map(|k| *k / self.scale).collect();
        let (origin, direction) = fit_line(&points)?;
        self.origin = origin;
        self.direction = facing(direction, self.direction);
        self.along = points
            .iter()
            .map(|p| (*p - origin).dot(self.direction))
            .collect();
        Some(self.place(&self.edge(self.first)?, rise, height))
    }

    /// The direction of points 1 and 2 above the far edge in `current` (work pixels, unit).
    ///
    /// Both sides get one direction, their average: sides converging upward would add a vertical
    /// vanishing point just above the keyboard and squash the near end of the scene.
    fn rise(&self, current: &Corners) -> Vec2 {
        let [top_left, top_right, right, left] = current.map(|c| Vec2::from(c) / self.scale);
        let back = -self.direction.perp();
        let side = |top: Vec2, bottom: Vec2| (top - bottom).try_normalize().unwrap_or(back);
        (side(top_left, left) + side(top_right, right))
            .try_normalize()
            .unwrap_or(back)
    }

    /// The direction and height (in white keys at the left end) of points 1 and 2 in `current`,
    /// measured on the keys as labeled now.
    fn shape(&self, current: &Corners) -> Option<(Vec2, f32)> {
        let [(_, key_left), _] = self.edge(self.first)?.ends;
        let [top_left, _, _, left] = current.map(|c| Vec2::from(c) / self.scale);
        Some((self.rise(current), top_left.distance(left) / key_left))
    }

    /// The far edge for the keys found starting at the black key `first`; `None` when the fit
    /// does not reach both ends of the piano.
    fn edge(&self, first: usize) -> Option<Edge> {
        let u = black_key_positions().get(first..first + self.along.len())?;
        let fit = if self.manual {
            Fit::best(u, &self.along)
        } else {
            Fit::robust(u, &self.along)
        }?;
        let point = |u: f32| Some(self.origin + self.direction * fit.at(u)?);
        let (left, right) = (point(0.0)?, point(WHITE_KEYS)?);
        let ends = [
            (left, point(1.0)?.distance(left)),
            (right, point(WHITE_KEYS - 1.0)?.distance(right)),
        ];
        Some(Edge {
            origin: self.origin,
            direction: self.direction,
            fit,
            ends,
        })
    }

    /// The four reference points on `edge`, points 1 and 2 `height` white keys along `rise`.
    ///
    /// Four points fix the whole projection, including how the keys are spaced along the far
    /// edge: the top edge, another horizontal line of the scene, must head for the same vanishing
    /// point as the far edge, or the projection would space the keys differently from the fit.
    /// So point 1 is placed from the key size at the left end, and point 2 where the line from
    /// point 1 toward that vanishing point crosses the right side.
    fn place(&self, edge: &Edge, rise: Vec2, height: f32) -> Corners {
        let [(left, key_left), (right, key_right)] = edge.ends;
        let top_left = left + rise * (height * key_left);
        let toward = edge.vanishing().map_or(edge.direction, |v| v - top_left);
        let top_right = homography::ray_hit(top_left, toward, right, rise)
            .unwrap_or(right + rise * (height * key_right));
        [top_left, top_right, right, left].map(|p| (p * self.scale).to_array())
    }
}

/// The far edge of the keyboard for one labeling of the keys found, in work pixels.
struct Edge {
    /// A point of the edge.
    origin: Vec2,
    /// Its direction, from low to high notes.
    direction: Vec2,
    /// Where the white keys lie along it.
    fit: Fit,
    /// Both ends of the 88 keys and the size of a white key there.
    ends: [(Vec2, f32); 2],
}

impl Edge {
    /// The point `u` white keys from the left end of the piano.
    fn point(&self, u: f32) -> Option<Vec2> {
        Some(self.origin + self.direction * self.fit.at(u)?)
    }

    /// Where the edge, extended, vanishes; `None` when it shows no perspective.
    fn vanishing(&self) -> Option<Vec2> {
        Some(self.origin + self.direction * self.fit.at_infinity()?)
    }
}

/// `v` or its opposite, whichever points along `toward`.
fn facing(v: Vec2, toward: Vec2) -> Vec2 {
    if v.dot(toward) < 0.0 { -v } else { v }
}

/// The direction straight up from the keyboard (perpendicular to its surface) in the picture, at
/// `at` on the far edge (work pixels, unit), and the focal length found on the way (picture
/// widths) when the picture told it. `None` when the keys do not tell which way is up, or tell
/// nonsense.
///
/// The far edge and the black keys are perpendicular on the keyboard. For a pinhole camera
/// centered on the picture, the vanishing points `a` and `b` of two perpendicular directions
/// satisfy `(a - c)·(b - c) = -f²`: that gives the focal length `f` (or a usual one when a direction
/// shows no perspective), then both directions in 3D, and up as their cross product, on the
/// camera's side of the keyboard.
fn vertical(
    size: Vec2,
    edge: &Edge,
    keys: &[Blob],
    at: Vec2,
    back: Vec2,
) -> Option<(Vec2, Option<f64>)> {
    let center = size.as_dvec2() / 2.0;
    // Coordinates centered on the picture, in picture widths, homogeneous: z = 0 for a direction
    // that shows no perspective.
    let width = f64::from(size.x);
    let local = |p: Vec2| (p.as_dvec2() - center) / width;
    let along = match edge.vanishing() {
        Some(v) => local(v).extend(1.0),
        None => edge.direction.as_dvec2().extend(0.0),
    };
    let across = vanishing_point(keys.iter().map(|k| (local(k.center), k.axis.as_dvec2())))?;
    let w = along.z * across.z;
    let squared = -(along.x * across.x + along.y * across.y) / w;
    let found = (w.abs() > 1e-12 && squared > 0.0)
        .then(|| squared.sqrt().clamp(FOCAL_RANGE.0, FOCAL_RANGE.1));
    let focal = found.unwrap_or(DEFAULT_FOCAL);
    // Picture point (homogeneous) to the 3D direction it is seen in, camera looking along z.
    let ray = |v: DVec3| DVec3::new(v.x / focal, v.y / focal, v.z);
    let mut up = ray(along).cross(ray(across)).try_normalize()?;
    let point = ray(local(at).extend(1.0));
    // The camera, at the origin, is above the keyboard.
    if up.dot(point) > 0.0 {
        up = -up;
    }
    let lifted = point + up * 0.01;
    if lifted.z <= 0.0 {
        return None;
    }
    let picture = |p: DVec3| DVec2::new(p.x, p.y) / p.z * focal * width + center;
    let direction = (picture(lifted) - picture(point))
        .as_vec2()
        .try_normalize()?;
    // Seen from above and in front, up leads away from the player like the black keys do.
    (direction.dot(back) > 0.0).then_some((direction, found))
}

/// Where lines through each point along its direction meet best (least squares), in homogeneous
/// coordinates: z = 0 when they are parallel. `None` for fewer than two lines.
fn vanishing_point(lines: impl Iterator<Item = (DVec2, DVec2)>) -> Option<DVec3> {
    let mut sum = DMat3::ZERO;
    let mut count = 0;
    for (point, direction) in lines {
        let normal = direction.perp().try_normalize()?;
        // The line, as `l · (x, y, 1) = 0`.
        let l = normal.extend(-normal.dot(point));
        sum += DMat3::from_cols(l * l.x, l * l.y, l * l.z);
        count += 1;
    }
    if count < 2 {
        return None;
    }
    // The point is the eigenvector of the smallest eigenvalue: inverse iteration, slightly
    // shifted so an exact meeting point does not make the matrix singular.
    let trace = sum.x_axis.x + sum.y_axis.y + sum.z_axis.z;
    let inverse = (sum + DMat3::IDENTITY * (trace * 1e-9)).inverse();
    let mut v = DVec3::ONE.normalize();
    for _ in 0..50 {
        v = (inverse * v).try_normalize()?;
    }
    Some(v)
}

/// The reference rectangle in the units of the detection: x in white keys from the left end of
/// the 88 keys, y from the far edge (0) to points 1 and 2 (−1). The top of the scene is at
/// −1 / [`crate::webcam::REFERENCE_HEIGHT`].
const SCENE: [Vec2; 4] = [
    Vec2::new(0.0, -1.0),
    Vec2::new(WHITE_KEYS, -1.0),
    Vec2::new(WHITE_KEYS, 0.0),
    Vec2::new(0.0, 0.0),
];

/// [`SCENE`] → picture through the reference points `corners`.
fn projection(corners: &Corners) -> Option<Mat3> {
    homography::from_quads(SCENE, corners.map(Vec2::from))
}

/// How far, in work pixels, the projection through `corners` puts each key found from where it
/// was found.
fn key_errors(detection: &Detection, corners: &Corners) -> Vec<f32> {
    let projection = projection(corners);
    detection
        .keys
        .iter()
        .zip(&black_key_positions()[detection.first..])
        .map(|(key, &u)| {
            projection
                .and_then(|h| homography::apply(&h, Vec2::new(u, 0.0)))
                .map_or(f32::INFINITY, |p| ((p - *key) / detection.scale).length())
        })
        .collect()
}

/// The gaps between consecutive values.
fn gaps(values: &[f32]) -> Vec<f32> {
    values.windows(2).map(|w| w[1] - w[0]).collect()
}

/// Looks for a keyboard in an RGBA frame. Points 1 and 2 go straight up from the keyboard, or
/// keep the direction of `current`, the reference points in use, when the picture does not tell
/// which way is up; their height is chosen so the scene fills the picture.
pub fn detect(
    width: u32,
    height: u32,
    rgba: &[u8],
    current: &Corners,
) -> Result<Detection, DetectError> {
    let gray = Gray::new(width, height, rgba).ok_or(DetectError::FrameMissing)?;
    let dark = gray.dark_mask();
    let mut tried = Vec::new();
    let mut pass = (0..DIRECTIONS)
        .map(|i| {
            let direction = Vec2::from_angle(PI * i as f32 / DIRECTIONS as f32);
            let pass = Pass::run(&gray, &dark, direction, gray.width / 20);
            tried.push((direction, pass.keys.len()));
            pass
        })
        .max_by_key(|pass| pass.keys.len())
        .ok_or(DetectError::FrameMissing)?;
    // Again exactly along the row found, with runs at most about two black keys wide: the
    // panel behind the keys, parallel to the row, is then cut away from them.
    if let Some((_, row)) = fit_line(&centers(&pass.keys)) {
        // The widest key, since perspective makes the near keys larger.
        let widest = pass.keys.iter().map(|k| k.width).fold(0.0, f32::max);
        let max_run = ((widest * 2.5).ceil() as usize).clamp(MIN_RUN * 2, gray.width / 20);
        let refined = Pass::run(&gray, &dark, row, max_run);
        tried.push((row, refined.keys.len()));
        if refined.keys.len() >= pass.keys.len() {
            pass = refined;
        }
    }
    if std::env::var_os("PIVIZ_DETECT_DEBUG").is_some() {
        debug::dump(width, height, rgba, &gray, &pass, &tried);
    }

    let mut keys = pass.keys;
    if keys.len() < MIN_KEYS {
        return Err(DetectError::TooFewKeys(keys.len()));
    }
    if keys.len() > BLACK_KEYS + 2 * MAX_SKIP {
        return Err(DetectError::NotAKeyboard);
    }
    let (_, row) = fit_line(&centers(&keys)).ok_or(DetectError::NotAKeyboard)?;
    let back = back_direction(&gray, &keys, row);
    for key in &mut keys {
        key.axis = facing(key.axis, back);
    }

    // The far end of each black key lies on the far edge of the keyboard; facing it, high notes
    // are on the right.
    let far_ends: Vec<Vec2> = keys.iter().map(|k| k.ends()[1]).collect();
    let (origin, direction) = robust_line(&far_ends).ok_or(DetectError::NotAKeyboard)?;
    let direction = facing(direction, back.perp());
    let mut far_ends: Vec<(f32, Vec2)> = far_ends
        .into_iter()
        .map(|p| ((p - origin).dot(direction), p))
        .collect();
    far_ends.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (first, kept) = label(&far_ends.iter().map(|f| f.0).collect::<Vec<_>>())
        .ok_or(DetectError::NotAKeyboard)?;
    let far_ends = &far_ends[kept];
    // The keys kept, for their direction: a misread blob would bend it.
    let kept_keys: Vec<Blob> = keys
        .iter()
        .filter(|k| far_ends.iter().any(|f| f.1 == k.ends()[1]))
        .copied()
        .collect();

    let scale = Vec2::new(
        gray.step as f32 / width as f32,
        gray.step as f32 / height as f32,
    );
    let mut detection = Detection {
        // Placed below.
        corners: *current,
        keys: far_ends.iter().map(|f| f.1 * scale).collect(),
        first,
        along: far_ends.iter().map(|f| f.0).collect(),
        origin,
        direction,
        scale,
        manual: false,
        focal: None,
    };
    let edge = detection.edge(first).ok_or(DetectError::NotAKeyboard)?;
    let middle = far_ends.iter().map(|f| f.1).sum::<Vec2>() / far_ends.len() as f32;
    let size = Vec2::new(gray.width as f32, gray.height as f32);
    let up = vertical(size, &edge, &kept_keys, middle, back);
    let rise = up.map_or_else(|| detection.rise(current), |(rise, _)| rise);
    detection.focal = up.and_then(|(_, focal)| focal).map(|f| f as f32);
    // The projection must put the keys back where they were found: a stray blob or a wrong
    // labeling can fit the spacing along the edge and still be wrong in the picture.
    let errors = key_errors(&detection, &detection.place(&edge, rise, DEFAULT_HEIGHT));
    let typical_error = median(&errors);
    if typical_error.is_nan() || typical_error > 0.3 * median(&gaps(&detection.along)) {
        return Err(DetectError::NotAKeyboard);
    }
    choose_octave(&gray, &mut detection, &keys, -back);
    let edge = detection
        .edge(detection.first)
        .ok_or(DetectError::NotAKeyboard)?;
    let height = fit_height(&detection, &edge, rise).unwrap_or(DEFAULT_HEIGHT);
    detection.corners = detection.place(&edge, rise, height);
    Ok(detection)
}

/// Octaves look alike: when an end of the keyboard is in the picture, picks the octave that puts
/// it where the white keys stop. From the outermost black keys found, walks along the white keys
/// (on a line just in front of the black keys) until they stop, which tells how many white keys
/// lie beyond on each side; the octave that brings those ends closest to the ends of an 88-key
/// piano wins. An error of a key or so (lens distortion) does not matter: an octave is 7 white
/// keys. Keeps the current octave when no end is seen.
fn choose_octave(gray: &Gray, detection: &mut Detection, keys: &[Blob], front: Vec2) {
    let first = detection.first;
    let positions = black_key_positions();
    let n = detection.along.len();
    // The line of the front ends of the black keys: the walk runs a little in front of it.
    let front_ends: Vec<Vec2> = keys.iter().map(|k| k.ends()[0]).collect();
    let Some((front_origin, front_direction)) = robust_line(&front_ends) else {
        return;
    };
    let Some(far_edge) = detection.edge(first) else {
        return;
    };
    let sample = |u: f32| {
        let edge = far_edge.point(u)?;
        let tip = homography::intersect(edge, front, front_origin, front_direction)?;
        gray.around(edge.lerp(tip, 1.25))
    };
    let (low, high) = (positions[first], positions[first + n - 1]);
    let whites: Vec<f32> = (low.ceil() as i32..high.floor() as i32)
        .filter_map(|i| sample(i as f32 + 0.5))
        .collect();
    if whites.len() < 4 {
        return;
    }
    let bright = median(&whites) * 0.75;
    // Where the white keys stop, walking from `from` by `step`; `None` if the picture ends first.
    let walk = |from: f32, step: f32| {
        let mut dark = 0;
        for i in 1..=(WHITE_KEYS / step.abs()) as i32 * 2 {
            let u = from + step * i as f32;
            match sample(u) {
                None => return None,
                Some(l) if l < bright => {
                    dark += 1;
                    if dark == 2 {
                        return Some(u - step * 1.5);
                    }
                }
                Some(_) => dark = 0,
            }
        }
        None
    };
    let ends = [(walk(low, -0.25), 0.0), (walk(high, 0.25), WHITE_KEYS)];
    if ends.iter().all(|(end, _)| end.is_none()) {
        return;
    }
    let white_per_octave = 7.0;
    let best = (-3..=3)
        .filter(|&octaves| detection.can_shift(octaves))
        .map(|octaves| {
            let miss: f32 = ends
                .iter()
                .filter_map(|&(end, target)| {
                    end.map(|e| (e + white_per_octave * octaves as f32 - target).abs())
                })
                .sum();
            (octaves, miss)
        })
        .min_by(|a, b| a.1.total_cmp(&b.1).then((a.0 != 0).cmp(&(b.0 != 0))));
    if let Some(first) = best.and_then(|(octaves, _)| detection.shifted(octaves)) {
        detection.first = first;
    }
}

/// The height of points 1 and 2 along `rise` (in white keys) that brings the top of the scene, where the
/// notes vanish, near the top of the picture above the middle of the keyboard: the notes then use
/// the whole picture. `None` when no height does.
fn fit_height(detection: &Detection, edge: &Edge, rise: Vec2) -> Option<f32> {
    /// Where the top of the scene should land (0: top of the picture).
    const TARGET: f32 = 0.03;
    let scene_top = Vec2::new(WHITE_KEYS / 2.0, -1.0 / crate::webcam::REFERENCE_HEIGHT);
    // Height of the scene top in the picture; `None` past the horizon.
    let reach = |height: f32| {
        let projection = projection(&detection.place(edge, rise, height))?;
        homography::apply(&projection, scene_top).map(|p| p.y)
    };
    let (mut low, mut high) = (0.3, 40.0);
    if reach(low)? < TARGET {
        return Some(low);
    }
    for _ in 0..30 {
        let mid = (low + high) / 2.0;
        if reach(mid).is_none_or(|y| y < TARGET) {
            high = mid;
        } else {
            low = mid;
        }
    }
    Some(low)
}

/// The keys found looking along one direction.
struct Pass {
    /// Dark pixels in runs as wide as a black key along the direction.
    mask: Vec<bool>,
    /// Blobs shaped like black keys.
    blobs: Vec<Blob>,
    /// The best row of them (indices into `blobs`).
    row: Vec<usize>,
    /// The row cleaned up, in order.
    keys: Vec<Blob>,
}

impl Pass {
    /// Looks for the black keys among the dark pixels lying in runs of `MIN_RUN..=max_run`
    /// pixels along `direction`.
    fn run(gray: &Gray, dark: &[bool], direction: Vec2, max_run: usize) -> Self {
        let mask = runs_along(dark, gray.width, gray.height, direction, max_run);
        let mut blobs = blobs(&mask, gray.width, gray.height);
        if blobs.len() > MAX_BLOBS {
            blobs.sort_by(|a, b| (b.length / b.width).total_cmp(&(a.length / a.width)));
            blobs.truncate(MAX_BLOBS);
        }
        let row = grow_row(&blobs, best_row(&blobs));
        let mut keys = chain(&blobs, &row);
        // The sides of the piano look like black keys at the ends of the row, but have a white
        // key on one side only.
        for _ in 0..MAX_SKIP {
            if keys.first().is_some_and(|k| !gray.flanked(k)) {
                keys.remove(0);
            }
            if keys.last().is_some_and(|k| !gray.flanked(k)) {
                keys.pop();
            }
        }
        Self {
            mask,
            blobs,
            row,
            keys,
        }
    }
}

/// The dark pixels lying in a run of `MIN_RUN..=max_run` dark pixels along `direction`.
fn runs_along(
    dark: &[bool],
    width: usize,
    height: usize,
    direction: Vec2,
    max_run: usize,
) -> Vec<bool> {
    let is_dark = |p: Vec2| {
        let (x, y) = (p.x.round(), p.y.round());
        x >= 0.0
            && y >= 0.0
            && (x as usize) < width
            && (y as usize) < height
            && dark[y as usize * width + x as usize]
    };
    dark.iter()
        .enumerate()
        .map(|(i, &d)| {
            if !d {
                return false;
            }
            let p = Vec2::new((i % width) as f32, (i / width) as f32);
            let count = |step: Vec2| {
                (1..=max_run)
                    .take_while(|&k| is_dark(p + step * k as f32))
                    .count()
            };
            let length = 1 + count(direction) + count(-direction);
            (MIN_RUN..=max_run).contains(&length)
        })
        .collect()
}

/// Which way the far edge is from the row of black keys: beyond the far end of a black key lies
/// the dark panel or the piano's body, beyond its near end a white key. Up the picture when
/// undecided.
fn back_direction(gray: &Gray, keys: &[Blob], row: Vec2) -> Vec2 {
    let normal = row.perp();
    let vote: f32 = keys
        .iter()
        .map(|k| {
            let ahead = if k.axis.dot(normal) >= 0.0 {
                k.axis
            } else {
                -k.axis
            };
            let reach = k.length * 0.6 + 2.0;
            match (
                gray.around(k.center + ahead * reach),
                gray.around(k.center - ahead * reach),
            ) {
                // Darker ahead: the far edge is ahead.
                (Some(a), Some(b)) => (b - a).signum(),
                _ => 0.0,
            }
        })
        .sum();
    if vote > 0.0 || (vote == 0.0 && normal.y <= 0.0) {
        normal
    } else {
        -normal
    }
}

/// The centers of `keys`.
fn centers(keys: &[Blob]) -> Vec<Vec2> {
    keys.iter().map(|k| k.center).collect()
}

/// With `PIVIZ_DETECT_DEBUG` set, each detection writes what it saw to `piviz-keydetect` in the
/// temporary folder: the frame, an image of the stages, and a log.
mod debug {
    use super::{Fit, Gray, Pass, black_key_positions, centers, fit_line, gaps, median};
    use bevy::math::Vec2;
    use std::fmt::Write as _;

    /// Writes `frame.ppm`, `stages.ppm` (gray picture, dark runs kept in red, key-like blobs in
    /// green, the best row in yellow, the keys kept in cyan) and `log.txt`.
    pub fn dump(
        width: u32,
        height: u32,
        rgba: &[u8],
        gray: &Gray,
        pass: &Pass,
        tried: &[(Vec2, usize)],
    ) {
        let dir = std::env::temp_dir().join("piviz-keydetect");
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let rgb: Vec<u8> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect();
        write_ppm(
            &dir.join("frame.ppm"),
            width as usize,
            height as usize,
            &rgb,
        );

        let (w, h) = (gray.width, gray.height);
        let mut img: Vec<u8> = gray
            .luma
            .iter()
            .zip(&pass.mask)
            .flat_map(|(&g, &m)| {
                let g = (g * 0.6) as u8;
                if m { [230, 40, 40] } else { [g, g, g] }
            })
            .collect();
        let mut segment = |a: Vec2, b: Vec2, c: [u8; 3]| {
            let steps = a.distance(b).ceil().max(1.0) as usize;
            for i in 0..=steps {
                let p = a.lerp(b, i as f32 / steps as f32);
                let (x, y) = (p.x as i32, p.y as i32);
                if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
                    let i = (y as usize * w + x as usize) * 3;
                    img[i..i + 3].copy_from_slice(&c);
                }
            }
        };
        let blobs = &pass.blobs;
        for b in blobs {
            let [near, far] = b.ends();
            segment(near, far, [40, 220, 40]);
        }
        for &i in &pass.row {
            let [near, far] = blobs[i].ends();
            segment(near, far, [250, 230, 40]);
        }
        for k in &pass.keys {
            let [near, far] = k.ends();
            for d in [-1.0, 0.0, 1.0] {
                let side = k.axis.perp() * d;
                segment(near + side, far + side, [40, 230, 250]);
            }
        }
        write_ppm(&dir.join("stages.ppm"), w, h, &img);

        let mut log = String::new();
        let _ = writeln!(
            log,
            "frame {width}x{height}, work {w}x{h} (step {})",
            gray.step
        );
        for (direction, keys) in tried {
            let angle = direction.to_angle().to_degrees();
            let _ = writeln!(log, "direction {angle:.0}°: {keys} keys");
        }
        let kept = pass.mask.iter().filter(|&&m| m).count();
        let _ = writeln!(log, "dark pixels kept: {kept}");
        let _ = writeln!(log, "key-like blobs: {}", blobs.len());
        let _ = writeln!(
            log,
            "best row: {}, after cleanup: {}",
            pass.row.len(),
            pass.keys.len()
        );
        for b in blobs.iter().take(60) {
            let _ = writeln!(
                log,
                "  blob at ({:.0},{:.0}) len {:.1} wid {:.1} axis ({:.2},{:.2}) area {:.0}",
                b.center.x, b.center.y, b.length, b.width, b.axis.x, b.axis.y, b.area
            );
        }
        let centers = centers(&pass.keys);
        if let Some((origin, direction)) = fit_line(&centers) {
            let mut along: Vec<f32> = centers
                .iter()
                .map(|p| (*p - origin).dot(direction))
                .collect();
            along.sort_by(f32::total_cmp);
            let gaps = gaps(&along);
            let _ = writeln!(log, "gaps between centers: {gaps:.1?}");
            let gap = median(&gaps);
            let positions = black_key_positions();
            for first in 0..(positions.len() + 1).saturating_sub(along.len()) {
                let u = &positions[first..first + along.len()];
                if let Some(fit) = Fit::best(u, &along) {
                    let error = fit.rms(u, &along) / gap;
                    let _ = writeln!(log, "  first {first}: error {error:.3}");
                }
            }
        }
        let _ = std::fs::write(dir.join("log.txt"), log);
        bevy::log::info!("key detection debug written to {}", dir.display());
    }

    /// A binary PPM image.
    fn write_ppm(path: &std::path::Path, w: usize, h: usize, rgb: &[u8]) {
        let mut data = format!("P6\n{w} {h}\n255\n").into_bytes();
        data.extend_from_slice(rgb);
        let _ = std::fs::write(path, data);
    }
}

/// Positions of the 36 black keys of an 88-key piano, in white keys from its left end: the same
/// layout the scene uses, so the projection puts the notes on the real keys.
fn black_key_positions() -> &'static [f32] {
    /// Computed once.
    static POSITIONS: LazyLock<Vec<f32>> = LazyLock::new(|| {
        let layout = Layout::new(1040.0, 600.0, true);
        (FIRST_KEY..=LAST_KEY)
            .filter(|&key| is_black(key))
            .map(|key| (layout.key_x[key as usize] + layout.span_w / 2.0) / layout.white_w)
            .collect()
    });
    &POSITIONS
}

/// A downscaled grayscale copy of the frame.
struct Gray {
    /// Width, in work pixels.
    width: usize,
    /// Height, in work pixels.
    height: usize,
    /// Frame pixels per work pixel, in each direction.
    step: usize,
    /// Brightness (0..255), row by row.
    luma: Vec<f32>,
}

impl Gray {
    /// Averages `step`×`step` blocks of the frame; `None` for a missing or tiny frame.
    fn new(width: u32, height: u32, rgba: &[u8]) -> Option<Self> {
        let (w0, h0) = (width as usize, height as usize);
        if rgba.len() < w0 * h0 * 4 {
            return None;
        }
        let step = w0.div_ceil(WORK_WIDTH).max(1);
        let (w, h) = (w0 / step, h0 / step);
        if w < 32 || h < 32 {
            return None;
        }
        let norm = 1.0 / (step * step) as f32;
        let mut luma = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let mut sum = 0.0;
                for row in y * step..(y + 1) * step {
                    let start = (row * w0 + x * step) * 4;
                    for p in rgba[start..start + step * 4].as_chunks::<4>().0 {
                        sum += 0.299 * f32::from(p[0])
                            + 0.587 * f32::from(p[1])
                            + 0.114 * f32::from(p[2]);
                    }
                }
                luma.push(sum * norm);
            }
        }
        Some(Self {
            width: w,
            height: h,
            step,
            luma,
        })
    }

    /// Mean brightness of the 3×3 pixels around `p`, `None` outside the picture.
    fn around(&self, p: Vec2) -> Option<f32> {
        let (x, y) = (p.x.round() as i64, p.y.round() as i64);
        let (w, h) = (self.width as i64, self.height as i64);
        if x < 1 || y < 1 || x + 1 >= w || y + 1 >= h {
            return None;
        }
        let sum: f32 = (-1..=1)
            .flat_map(|dy| (-1..=1).map(move |dx| ((y + dy) * w + x + dx) as usize))
            .map(|i| self.luma[i])
            .sum();
        Some(sum / 9.0)
    }

    /// Whether `key` has something brighter than itself on both sides, as white keys are; the
    /// side of the piano has a white key on one side only.
    fn flanked(&self, key: &Blob) -> bool {
        let Some(inside) = self.around(key.center) else {
            return true;
        };
        let side = key.axis.perp() * (key.width * 1.1 + 2.0);
        [key.center + side, key.center - side]
            .iter()
            .all(|&p| self.around(p).is_none_or(|b| b > inside + 10.0))
    }

    /// Pixels much darker than their neighborhood.
    fn dark_mask(&self) -> Vec<bool> {
        let (w, h) = (self.width, self.height);
        // Summed-area table: the mean of any rectangle in four lookups.
        let mut integral = vec![0.0f64; (w + 1) * (h + 1)];
        for y in 0..h {
            let mut row = 0.0;
            for x in 0..w {
                row += f64::from(self.luma[y * w + x]);
                integral[(y + 1) * (w + 1) + x + 1] = integral[y * (w + 1) + x + 1] + row;
            }
        }
        let radius = (w / 48).max(3);
        let mut mask = vec![false; w * h];
        for (i, dark) in mask.iter_mut().enumerate() {
            let (x, y) = (i % w, i / w);
            let (x0, x1) = (x.saturating_sub(radius), (x + radius + 1).min(w));
            let (y0, y1) = (y.saturating_sub(radius), (y + radius + 1).min(h));
            let sum = integral[y1 * (w + 1) + x1]
                - integral[y0 * (w + 1) + x1]
                - integral[y1 * (w + 1) + x0]
                + integral[y0 * (w + 1) + x0];
            let mean = (sum / ((x1 - x0) * (y1 - y0)) as f64) as f32;
            let g = self.luma[i];
            *dark = g < mean * DARK_RATIO && mean - g > DARK_MARGIN;
        }
        mask
    }
}

/// A dark blob shaped like a black key.
#[derive(Clone, Copy, Debug)]
struct Blob {
    /// Center, in work pixels.
    center: Vec2,
    /// Direction of its long side (toward the far edge once that is known).
    axis: Vec2,
    /// Length along `axis`, in work pixels.
    length: f32,
    /// Width across `axis`, in work pixels.
    width: f32,
    /// Pixel count.
    area: f32,
}

impl Blob {
    /// Both ends along `axis`: the near one, then the far one.
    fn ends(&self) -> [Vec2; 2] {
        let half = self.axis * (self.length / 2.0);
        [self.center - half, self.center + half]
    }
}

/// Running sums of the pixel coordinates of a blob.
#[derive(Default)]
struct Moments {
    /// Pixel count.
    n: f64,
    /// Sum of x.
    x: f64,
    /// Sum of y.
    y: f64,
    /// Sum of x².
    xx: f64,
    /// Sum of y².
    yy: f64,
    /// Sum of x·y.
    xy: f64,
}

impl Moments {
    /// Adds the pixel at column `x`, row `y`.
    fn add(&mut self, x: usize, y: usize) {
        let (x, y) = (x as f64 + 0.5, y as f64 + 0.5);
        self.n += 1.0;
        self.x += x;
        self.y += y;
        self.xx += x * x;
        self.yy += y * y;
        self.xy += x * y;
    }

    /// The blob as a rectangle with the same spread, if it looks like a black key: elongated and
    /// filled.
    fn blob(&self) -> Option<Blob> {
        let n = self.n;
        let (mx, my) = (self.x / n, self.y / n);
        let (cxx, cyy, cxy) = (
            self.xx / n - mx * mx,
            self.yy / n - my * my,
            self.xy / n - mx * my,
        );
        let mid = (cxx + cyy) / 2.0;
        let spread = (((cxx - cyy) / 2.0).powi(2) + cxy * cxy).sqrt();
        let (major, minor) = (mid + spread, (mid - spread).max(1.0 / 12.0));
        let angle = 0.5 * (2.0 * cxy).atan2(cxx - cyy);
        // A uniform bar of length L has variance L²/12 along it.
        let length = (12.0 * major).sqrt() as f32;
        let width = (12.0 * minor).sqrt() as f32;
        let fill = n as f32 / (length * width);
        let key_like = length >= 2.0 * width && width >= 1.5 && (0.5..=1.5).contains(&fill);
        key_like.then(|| Blob {
            center: Vec2::new(mx as f32, my as f32),
            axis: Vec2::new(angle.cos() as f32, angle.sin() as f32),
            length,
            width,
            area: n as f32,
        })
    }
}

/// The connected groups of mask pixels (4-neighbors) that look like black keys.
fn blobs(mask: &[bool], width: usize, height: usize) -> Vec<Blob> {
    let max_area = (width * height / 150) as f64;
    let mut seen = vec![false; mask.len()];
    let mut stack = Vec::new();
    let mut found = Vec::new();
    for (start, &dark) in mask.iter().enumerate() {
        if !dark || seen[start] {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        let mut moments = Moments::default();
        while let Some(i) = stack.pop() {
            let (x, y) = (i % width, i / width);
            moments.add(x, y);
            let neighbors = [
                (x > 0).then(|| i - 1),
                (x + 1 < width).then(|| i + 1),
                (y > 0).then(|| i - width),
                (y + 1 < height).then(|| i + width),
            ];
            for j in neighbors.into_iter().flatten() {
                if mask[j] && !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            }
        }
        if (10.0..=max_area).contains(&moments.n)
            && let Some(blob) = moments.blob()
        {
            found.push(blob);
        }
    }
    found
}

/// Whether two sizes are within a factor `tolerance` of each other.
fn similar(a: f32, b: f32, tolerance: f32) -> bool {
    let ratio = a / b;
    ratio > 1.0 / tolerance && ratio < tolerance
}

/// The largest set of similar blobs lying in one row across their long sides.
fn best_row(blobs: &[Blob]) -> Vec<usize> {
    let mut best = Vec::new();
    for (i, a) in blobs.iter().enumerate() {
        for b in &blobs[i + 1..] {
            if !similar(a.width, b.width, 1.6) || !similar(a.length, b.length, 1.6) {
                continue;
            }
            let Some(direction) = (b.center - a.center).try_normalize() else {
                continue;
            };
            if direction.dot(a.axis).abs() > 0.6 || direction.dot(b.axis).abs() > 0.6 {
                continue;
            }
            let normal = direction.perp();
            let (width, length) = ((a.width + b.width) / 2.0, (a.length + b.length) / 2.0);
            let on_row = |k: &Blob| {
                (k.center - a.center).dot(normal).abs() < 0.3 * length
                    && similar(k.width, width, 1.8)
                    && similar(k.length, length, 1.8)
                    && direction.dot(k.axis).abs() <= 0.6
            };
            if blobs.iter().filter(|k| on_row(k)).count() > best.len() {
                best = (0..blobs.len()).filter(|&k| on_row(&blobs[k])).collect();
            }
        }
    }
    best
}

/// Extends a row found among blobs of similar size to the whole keyboard: perspective makes the
/// keys grow toward the near end and turn, so each round fits their width and length as straight
/// lines of the position along the row, and takes in the blobs matching that model.
fn grow_row(blobs: &[Blob], mut row: Vec<usize>) -> Vec<usize> {
    for _ in 0..6 {
        let row_centers: Vec<Vec2> = row.iter().map(|&i| blobs[i].center).collect();
        let Some((origin, direction)) = fit_line(&row_centers) else {
            break;
        };
        let along = |b: &Blob| (b.center - origin).dot(direction);
        let model = |size: fn(&Blob) -> f32| {
            let points: Vec<(f32, f32)> = row
                .iter()
                .map(|&i| (along(&blobs[i]), size(&blobs[i])))
                .collect();
            line_through(&points)
        };
        let (Some(width), Some(length)) = (model(|b| b.width), model(|b| b.length)) else {
            break;
        };
        let grown: Vec<usize> = (0..blobs.len())
            .filter(|&k| {
                let b = &blobs[k];
                let t = along(b);
                let (w, l) = (width(t), length(t));
                w > 1.0
                    && l > 2.0
                    && (b.center - origin).perp_dot(direction).abs() < 0.35 * l
                    && similar(b.width, w, 1.5)
                    && similar(b.length, l, 1.5)
                    && direction.dot(b.axis).abs() <= 0.92
            })
            .collect();
        if grown.len() <= row.len() {
            break;
        }
        row = grown;
    }
    row
}

/// The least squares line through `points`, as a function; flat with fewer than 3 points.
fn line_through(points: &[(f32, f32)]) -> Option<impl Fn(f32) -> f32 + use<>> {
    if points.is_empty() {
        return None;
    }
    let n = points.len() as f32;
    let (mx, my) = points
        .iter()
        .fold((0.0, 0.0), |(x, y), p| (x + p.0 / n, y + p.1 / n));
    let (sxy, sxx) = points.iter().fold((0.0, 0.0), |(xy, xx), p| {
        (xy + (p.0 - mx) * (p.1 - my), xx + (p.0 - mx).powi(2))
    });
    let slope = if points.len() >= 3 && sxx > 1e-6 {
        sxy / sxx
    } else {
        0.0
    };
    Some(move |x: f32| my + slope * (x - mx))
}

/// The blobs of a row in order, cleaned up: of two blobs much closer than usual (one key seen
/// twice) the smaller is dropped, and the row is cut at gaps much wider than their neighbors (a
/// key hidden or missed), keeping the longest piece.
fn chain(blobs: &[Blob], row: &[usize]) -> Vec<Blob> {
    let row_centers: Vec<Vec2> = row.iter().map(|&i| blobs[i].center).collect();
    let Some((origin, direction)) = fit_line(&row_centers) else {
        return Vec::new();
    };
    let mut keys: Vec<(f32, Blob)> = row
        .iter()
        .map(|&i| ((blobs[i].center - origin).dot(direction), blobs[i]))
        .collect();
    keys.sort_by(|a, b| a.0.total_cmp(&b.0));

    loop {
        let gaps: Vec<f32> = keys.windows(2).map(|w| w[1].0 - w[0].0).collect();
        let typical = median(&gaps);
        let Some(i) = gaps.iter().position(|&g| g < 0.45 * typical) else {
            break;
        };
        let drop = if keys[i].1.area < keys[i + 1].1.area {
            i
        } else {
            i + 1
        };
        keys.remove(drop);
    }

    let gaps: Vec<f32> = keys.windows(2).map(|w| w[1].0 - w[0].0).collect();
    let mut best = 0..0;
    let mut start = 0;
    for (i, &gap) in gaps.iter().enumerate() {
        let around = &gaps[i.saturating_sub(3)..(i + 4).min(gaps.len())];
        if gap > 2.2 * median(around) {
            if i + 1 - start > best.len() {
                best = start..i + 1;
            }
            start = i + 1;
        }
    }
    if keys.len() - start > best.len() {
        best = start..keys.len();
    }
    keys[best].iter().map(|k| k.1).collect()
}

/// Which of the 36 black keys the keys found are, from their positions along the far edge: the
/// placement whose spacing fits best. Up to [`MAX_SKIP`] blobs at each end of the row may be
/// left out (the side of the piano, a knob), as few as possible. Returns the index of the first
/// key kept and the range of keys kept. Placements an octave apart fit equally well: the one
/// closest to the middle of the keyboard wins.
fn label(along: &[f32]) -> Option<(usize, Range<usize>)> {
    let positions = black_key_positions();
    let gap = median(&gaps(along));
    if gap <= 0.0 {
        return None;
    }
    let middle = (BLACK_KEYS - 1) as f32 / 2.0;
    for skipped in 0..=2 * MAX_SKIP {
        let mut scores: Vec<(usize, Range<usize>, f32)> = Vec::new();
        for start in 0..=skipped.min(MAX_SKIP) {
            let skipped_end = skipped - start;
            let Some(end) = along.len().checked_sub(skipped_end) else {
                continue;
            };
            if skipped_end > MAX_SKIP || end < start + MIN_KEYS {
                continue;
            }
            let kept = &along[start..end];
            let Some(last_first) = BLACK_KEYS.checked_sub(kept.len()) else {
                continue;
            };
            for first in 0..=last_first {
                let u = &positions[first..first + kept.len()];
                if let Some(fit) = Fit::best(u, kept) {
                    scores.push((first, start..end, fit.rms(u, kept) / gap));
                }
            }
        }
        let best = scores.iter().map(|s| s.2).fold(f32::INFINITY, f32::min);
        if best > MAX_FIT_ERROR {
            continue;
        }
        let off_center = |s: &(usize, Range<usize>, f32)| {
            (s.0 as f32 + (s.1.len() - 1) as f32 / 2.0 - middle).abs()
        };
        return scores
            .into_iter()
            .filter(|s| s.2 <= best * 1.3 + 0.02)
            .min_by(|a, b| off_center(a).total_cmp(&off_center(b)))
            .map(|s| (s.0, s.1));
    }
    None
}

/// The line closest to the points (total least squares): a point on it and its direction,
/// pointing right in the picture.
fn fit_line(points: &[Vec2]) -> Option<(Vec2, Vec2)> {
    if points.len() < 2 {
        return None;
    }
    let n = points.len() as f32;
    let mean = points.iter().copied().sum::<Vec2>() / n;
    let (mut xx, mut yy, mut xy) = (0.0, 0.0, 0.0);
    for p in points {
        let d = *p - mean;
        xx += d.x * d.x;
        yy += d.y * d.y;
        xy += d.x * d.y;
    }
    let angle = 0.5 * (2.0 * xy).atan2(xx - yy);
    let direction = Vec2::new(angle.cos(), angle.sin());
    let direction = if direction.x < 0.0 {
        -direction
    } else {
        direction
    };
    Some((mean, direction))
}

/// [`fit_line`] again without the points far off it.
fn robust_line(points: &[Vec2]) -> Option<(Vec2, Vec2)> {
    let (origin, direction) = fit_line(points)?;
    let distances: Vec<f32> = points
        .iter()
        .map(|p| (*p - origin).perp_dot(direction).abs())
        .collect();
    let limit = (3.0 * median(&distances)).max(1.0);
    let kept: Vec<Vec2> = points
        .iter()
        .zip(&distances)
        .filter(|(_, d)| **d <= limit)
        .map(|(p, _)| *p)
        .collect();
    if kept.len() < MIN_KEYS {
        Some((origin, direction))
    } else {
        fit_line(&kept)
    }
}

/// The middle value (0 for none).
fn median(values: &[f32]) -> f32 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f32::total_cmp);
    sorted.get(sorted.len() / 2).copied().unwrap_or(0.0)
}

/// Position along the far edge `s` of the key at `u` white keys from the left end: a line seen
/// in perspective, s = (a·u + b) / (c·u + 1), on centered and scaled values for accuracy.
#[derive(Clone, Copy, Debug)]
struct Fit {
    /// Numerator slope.
    a: f64,
    /// Numerator offset.
    b: f64,
    /// Denominator slope: 0 without perspective.
    c: f64,
    /// Mean of u.
    u0: f64,
    /// Spread of u.
    us: f64,
    /// Mean of s.
    s0: f64,
    /// Spread of s.
    ss: f64,
}

impl Fit {
    /// Least squares fit of `s` against `u`, with perspective or without (affine). `None` when
    /// degenerate, or when the keyboard would cross the horizon between its two ends.
    fn new(u: &[f32], s: &[f32], perspective: bool) -> Option<Self> {
        let n = u.len() as f64;
        let mean = |v: &[f32]| v.iter().map(|&x| f64::from(x)).sum::<f64>() / n;
        let spread = |v: &[f32], m: f64| {
            (v.iter().map(|&x| (f64::from(x) - m).powi(2)).sum::<f64>() / n).sqrt()
        };
        let (u0, s0) = (mean(u), mean(s));
        let (us, ss) = (spread(u, u0), spread(s, s0));
        if us < 1e-9 || ss < 1e-9 {
            return None;
        }
        // a·x + b − c·x·y = y for each key, in the centered and scaled x and y.
        let mut m = [[0.0; 3]; 3];
        let mut r = [0.0; 3];
        for (&ui, &si) in u.iter().zip(s) {
            let x = (f64::from(ui) - u0) / us;
            let y = (f64::from(si) - s0) / ss;
            let row = [x, 1.0, if perspective { -x * y } else { 0.0 }];
            for (mi, (ri, vi)) in m.iter_mut().zip(r.iter_mut().zip(row)) {
                for (mij, vj) in mi.iter_mut().zip(row) {
                    *mij += vi * vj;
                }
                *ri += vi * y;
            }
        }
        if !perspective {
            m[2][2] = 1.0;
        }
        let [a, b, c] = homography::solve(m, r)?;
        let fit = Self {
            a,
            b,
            c,
            u0,
            us,
            s0,
            ss,
        };
        (fit.denominator(0.0) > 0.05 && fit.denominator(WHITE_KEYS) > 0.05).then_some(fit)
    }

    /// The perspective fit when it is clearly better than the affine one (extrapolating to the
    /// ends of the keyboard amplifies a needless perspective term).
    fn best(u: &[f32], s: &[f32]) -> Option<Self> {
        let affine = Self::new(u, s, false);
        let perspective = (u.len() >= 6).then(|| Self::new(u, s, true)).flatten();
        match (affine, perspective) {
            (Some(a), Some(p)) => Some(if p.rms(u, s) < 0.8 * a.rms(u, s) {
                p
            } else {
                a
            }),
            (a, p) => a.or(p),
        }
    }

    /// [`Fit::best`] again without the keys far off it: one key misread at a corner of the piano
    /// would otherwise pull the whole projection.
    fn robust(u: &[f32], s: &[f32]) -> Option<Self> {
        let fit = Self::best(u, s)?;
        let errors: Vec<f32> = u
            .iter()
            .zip(s)
            .map(|(&ui, &si)| fit.at(ui).map_or(f32::INFINITY, |p| (p - si).abs()))
            .collect();
        let limit = (3.0 * median(&errors)).max(1.0);
        let (u, s): (Vec<f32>, Vec<f32>) = u
            .iter()
            .zip(s)
            .zip(&errors)
            .filter(|(_, e)| **e <= limit)
            .map(|((u, s), _)| (*u, *s))
            .unzip();
        if u.len() < MIN_KEYS {
            return Some(fit);
        }
        Self::best(&u, &s).or(Some(fit))
    }

    /// c·x + 1 at `u`: must stay positive between the two ends of the keyboard.
    fn denominator(&self, u: f32) -> f64 {
        self.c * (f64::from(u) - self.u0) / self.us + 1.0
    }

    /// s at `u`.
    fn at(&self, u: f32) -> Option<f32> {
        let x = (f64::from(u) - self.u0) / self.us;
        let d = self.denominator(u);
        (d > 1e-6).then(|| ((self.a * x + self.b) / d * self.ss + self.s0) as f32)
    }

    /// The limit of s for keys infinitely far along the line: its vanishing point. `None` without
    /// perspective.
    fn at_infinity(&self) -> Option<f32> {
        (self.c.abs() > 1e-9).then(|| (self.a / self.c * self.ss + self.s0) as f32)
    }

    /// Root mean square error over the keys.
    fn rms(&self, u: &[f32], s: &[f32]) -> f32 {
        let sum: f32 = u
            .iter()
            .zip(s)
            .map(|(&ui, &si)| self.at(ui).map_or(f32::INFINITY, |p| (p - si).powi(2)))
            .sum();
        (sum / u.len() as f32).sqrt()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::homography;
    use crate::webcam::DEFAULT_CORNERS;
    use bevy::math::Mat3;

    /// Frame size of the synthetic pictures.
    const W: u32 = 1280;
    const H: u32 = 720;

    /// A keyboard seen through `image_from_keys` (keyboard coordinates: x in white keys from the
    /// left end, 0..52; y from the far edge toward the player, 0..6), with dark lines between the
    /// white keys. Around it: a dark body everywhere, or with `wall`, a dark panel behind the
    /// keys and a bright wall beyond.
    fn render(image_from_keys: &Mat3, wall: bool) -> Vec<u8> {
        let keys_from_image = image_from_keys.inverse();
        let blacks = black_key_positions();
        let mut data = Vec::with_capacity((W * H * 4) as usize);
        for y in 0..H {
            for x in 0..W {
                let p = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                let q = homography::apply(&keys_from_image, p).unwrap_or(Vec2::splat(-99.0));
                let on_keys = (0.0..WHITE_KEYS).contains(&q.x) && (0.0..6.0).contains(&q.y);
                let on_panel =
                    (-0.8..WHITE_KEYS + 0.8).contains(&q.x) && (-0.8..6.3).contains(&q.y);
                let luma = if on_keys {
                    if q.y < 3.7 && blacks.iter().any(|b| (q.x - b).abs() < 0.29) {
                        25
                    } else if (q.x - q.x.round()).abs() < 0.03 {
                        140
                    } else {
                        225
                    }
                } else if !wall {
                    60
                } else if on_panel {
                    30
                } else {
                    200
                };
                data.extend_from_slice(&[luma, luma, luma, 255]);
            }
        }
        data
    }

    /// The keyboard quad (far edge first) drawn at `image` corners.
    fn view(image: [Vec2; 4]) -> Mat3 {
        let keys = [
            Vec2::new(0.0, 0.0),
            Vec2::new(WHITE_KEYS, 0.0),
            Vec2::new(WHITE_KEYS, 6.0),
            Vec2::new(0.0, 6.0),
        ];
        homography::from_quads(keys, image).unwrap()
    }

    /// About 29 white keys in the middle of the keyboard, from behind the player.
    fn front_view() -> Mat3 {
        view([
            Vec2::new(-500.0, 300.0),
            Vec2::new(1780.0, 280.0),
            Vec2::new(2050.0, 640.0),
            Vec2::new(-760.0, 660.0),
        ])
    }

    /// Most of the keyboard, turned about 25° and seen from its left: the high end is nearer and
    /// larger, a dark panel behind the keys touches the black keys.
    fn turned_view() -> Mat3 {
        view([
            Vec2::new(150.0, 120.0),
            Vec2::new(1300.0, 610.0),
            Vec2::new(1120.0, 760.0),
            Vec2::new(60.0, 210.0),
        ])
    }

    /// Where the keyboard point `p` is in the picture, in 0..1 coordinates.
    fn expected(view: &Mat3, p: Vec2) -> Vec2 {
        homography::apply(view, p).unwrap() / Vec2::new(W as f32, H as f32)
    }

    /// Checks that points 4 and 3 are the two ends of the far edge.
    fn assert_ends(found: &Detection, view: &Mat3) {
        let left = expected(view, Vec2::ZERO);
        let right = expected(view, Vec2::new(WHITE_KEYS, 0.0));
        let [_, _, bottom_right, bottom_left] = found.corners.map(Vec2::from);
        assert!(bottom_left.distance(left) < 0.01, "{bottom_left} vs {left}");
        assert!(
            bottom_right.distance(right) < 0.01,
            "{bottom_right} vs {right}"
        );
    }

    #[test]
    fn finds_the_ends_of_the_keyboard_beyond_the_picture() {
        let view = front_view();
        let found = detect(W, H, &render(&view, false), &DEFAULT_CORNERS).unwrap();
        assert!(found.keys.len() >= 18, "{} keys", found.keys.len());
        assert_ends(&found, &view);
        let [top_left, top_right, bottom_right, bottom_left] = found.corners.map(Vec2::from);
        // Points 1 and 2 above the far edge, in the direction of the current points.
        assert!(top_left.y < bottom_left.y && top_right.y < bottom_right.y);
    }

    #[test]
    fn finds_a_turned_keyboard_with_a_panel_behind() {
        let view = turned_view();
        let found = detect(W, H, &render(&view, true), &DEFAULT_CORNERS).unwrap();
        assert!(found.keys.len() >= 25, "{} keys", found.keys.len());
        assert_ends(&found, &view);
        // The near (right) end is larger: its side is taller.
        let [top_left, top_right, bottom_right, bottom_left] = found.corners.map(Vec2::from);
        let aspect = Vec2::new(W as f32, H as f32);
        let side = |a: Vec2, b: Vec2| ((a - b) * aspect).length();
        assert!(side(top_right, bottom_right) > 1.3 * side(top_left, bottom_left));
    }

    /// Checks that the projection the points define puts every black key of the scene on the
    /// real one, not only the two ends.
    fn assert_keys_line_up(found: &Detection, view: &Mat3) {
        let projection = projection(&found.corners).unwrap();
        for &u in black_key_positions() {
            let p = Vec2::new(u, 0.0);
            let projected = homography::apply(&projection, p).unwrap();
            let real = expected(view, p);
            assert!(
                projected.distance(real) < 0.004,
                "key at {u}: {projected} vs {real}"
            );
        }
    }

    #[test]
    fn the_projection_puts_every_key_in_place() {
        for (view, wall) in [(front_view(), false), (turned_view(), true)] {
            let found = detect(W, H, &render(&view, wall), &DEFAULT_CORNERS).unwrap();
            assert_keys_line_up(&found, &view);
        }
    }

    #[test]
    fn detecting_again_gives_the_same_points() {
        let view = front_view();
        let picture = render(&view, false);
        let first = detect(W, H, &picture, &DEFAULT_CORNERS).unwrap();
        let again = detect(W, H, &picture, &first.corners).unwrap();
        for (a, b) in first.corners.iter().zip(&again.corners) {
            assert!(
                Vec2::from(*a).distance(Vec2::from(*b)) < 0.005,
                "{a:?} vs {b:?}"
            );
        }
    }

    #[test]
    fn the_scene_reaches_the_top_of_the_picture() {
        for (view, wall) in [(front_view(), false), (turned_view(), true)] {
            let found = detect(W, H, &render(&view, wall), &DEFAULT_CORNERS).unwrap();
            let projection = projection(&found.corners).unwrap();
            let top = Vec2::new(WHITE_KEYS / 2.0, -1.0 / crate::webcam::REFERENCE_HEIGHT);
            let y = homography::apply(&projection, top).unwrap().y;
            assert!((y - 0.03).abs() < 0.005, "top of the scene at {y}");
        }
    }

    #[test]
    fn octaves_can_be_shifted_and_back() {
        let mut found = detect(W, H, &render(&front_view(), false), &DEFAULT_CORNERS).unwrap();
        let before = found.corners;
        let lower = found.shift(-1, &before).unwrap();
        // The keys found are now lower notes: the left end of the piano is closer to them.
        assert!(lower[3][0] > before[3][0]);
        let back = found.shift(1, &lower).unwrap();
        for (a, b) in back.iter().zip(&before) {
            assert!(Vec2::from(*a).distance(Vec2::from(*b)) < 1e-4);
        }
        assert!(found.shift(10, &back).is_none());
    }

    #[test]
    fn moving_a_key_by_hand_moves_the_grid() {
        let mut found = detect(W, H, &render(&front_view(), false), &DEFAULT_CORNERS).unwrap();
        let before = found.corners;
        let keys = found.keys.clone();
        let mut corners = before;
        // Every key said to be further from the first one: the keys spread out, the piano grows.
        for (i, key) in keys.iter().enumerate() {
            let to = keys[0] + (*key - keys[0]) * 1.1;
            corners = found.move_key(i, to, &corners).unwrap();
        }
        assert!(corners[2][0] > before[2][0] + 0.05);
        for (i, key) in keys.iter().enumerate() {
            corners = found.move_key(i, *key, &corners).unwrap();
        }
        for (a, b) in corners.iter().zip(&before) {
            assert!(
                Vec2::from(*a).distance(Vec2::from(*b)) < 2e-3,
                "{corners:?}"
            );
        }
        assert!(found.move_key(100, keys[0], &corners).is_none());
    }

    #[test]
    fn rejects_a_picture_without_a_keyboard() {
        let mut seed = 1u32;
        let noise: Vec<u8> = (0..W * H * 4)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed >> 24) as u8
            })
            .collect();
        assert!(detect(W, H, &noise, &DEFAULT_CORNERS).is_err());
        assert_eq!(
            detect(W, H, &[], &DEFAULT_CORNERS).unwrap_err(),
            DetectError::FrameMissing
        );
    }

    /// A pinhole camera looking at the middle of the keyboard from `azimuth` degrees around it
    /// (0: behind the player, 90: from the high end) and `elevation` degrees above it: where a
    /// point at keyboard coordinates `k`, `height` centimeters above the keyboard, is seen. The
    /// camera is turned `roll` degrees around its axis.
    fn camera(azimuth: f32, elevation: f32, roll: f32) -> impl Fn(Vec2, f32) -> Vec2 {
        use bevy::math::{Quat, Vec3};
        let (a, e) = (azimuth.to_radians(), elevation.to_radians());
        let distance = 150.0;
        let eye = Vec3::new(a.sin() * e.cos(), -a.cos() * e.cos(), e.sin()) * distance;
        let forward = (-eye).normalize();
        let turn = Quat::from_axis_angle(forward, roll.to_radians());
        let right = turn * forward.cross(Vec3::Z).normalize();
        let up = right.cross(forward);
        let focal = W as f32 * 0.9 * distance / 130.0;
        // Keyboard coordinates to centimeters: white keys 2.35 cm, far edge 7.5 cm behind.
        move |k: Vec2, height: f32| {
            let p = Vec3::new(k.x * 2.35 - 61.1, 7.5 - k.y * 2.5, height) - eye;
            let z = p.dot(forward);
            Vec2::new(
                W as f32 / 2.0 + focal * p.dot(right) / z,
                H as f32 / 2.0 - focal * p.dot(up) / z,
            )
        }
    }

    /// The keyboard as seen by [`camera`], without roll.
    fn camera_view(azimuth: f32, elevation: f32) -> Mat3 {
        rolled_view(azimuth, elevation, 0.0)
    }

    /// The keyboard as seen by [`camera`].
    fn rolled_view(azimuth: f32, elevation: f32, roll: f32) -> Mat3 {
        let project = camera(azimuth, elevation, roll);
        let keys = [
            Vec2::new(0.0, 0.0),
            Vec2::new(WHITE_KEYS, 0.0),
            Vec2::new(WHITE_KEYS, 6.0),
            Vec2::new(0.0, 6.0),
        ];
        view(keys.map(|k| project(k, 0.0)))
    }

    /// Angle, in degrees, between the direction of points 1 and 2 in `found` and straight up
    /// from the keyboard as `camera` sees it, in the middle of the keys found.
    fn tilt_error(found: &Detection, azimuth: f32, elevation: f32, roll: f32) -> f32 {
        let project = camera(azimuth, elevation, roll);
        let size = Vec2::new(W as f32, H as f32);
        let middle = found.keys.iter().sum::<Vec2>() / found.keys.len() as f32 * size;
        let view = rolled_view(azimuth, elevation, roll);
        let on_keyboard = homography::apply(&view.inverse(), middle).unwrap();
        let up = (project(on_keyboard, 10.0) - project(on_keyboard, 0.0)).normalize();
        let [top_left, _, _, left] = found.corners.map(|c| Vec2::from(c) * size);
        let rise = (top_left - left).normalize();
        rise.angle_to(up).to_degrees().abs()
    }

    #[test]
    fn points_1_and_2_go_straight_up() {
        // Points 1 and 2 lying far to the right: the result must not follow them.
        let slanted: Corners = [[0.4, 0.55], [0.95, 0.5], [0.9, 0.62], [0.1, 0.62]];
        for elevation in [25.0, 40.0, 60.0] {
            for azimuth in [0.0, 15.0, 30.0, 45.0, -30.0] {
                for roll in [0.0, 20.0, -25.0] {
                    let view = rolled_view(azimuth, elevation, roll);
                    let found = detect(W, H, &render(&view, true), &slanted)
                        .unwrap_or_else(|e| panic!("{elevation} {azimuth} {roll}: {e:?}"));
                    let error = tilt_error(&found, azimuth, elevation, roll);
                    // Usually under a degree; up to 5° when the far edge vanishes far away and
                    // its vanishing point, from the spacing of the keys, is less sure.
                    assert!(error < 6.0, "{elevation} {azimuth} {roll}: {error:.1}°");
                }
            }
        }
    }

    /// Largest distance between a black key projected through the points and the real one.
    fn worst_key(corners: &Corners, view: &Mat3) -> f32 {
        let Some(projection) = projection(corners) else {
            return f32::INFINITY;
        };
        black_key_positions()
            .iter()
            .map(|&u| {
                let p = Vec2::new(u, 0.0);
                homography::apply(&projection, p).map_or(f32::INFINITY, |q| {
                    ((q - expected(view, p)) * Vec2::new(W as f32, H as f32)).length()
                })
            })
            .fold(0.0, f32::max)
    }

    /// Camera positions around the keyboard: `cargo test --release sweep -- --ignored
    /// --nocapture`.
    #[test]
    #[ignore = "prints a table"]
    fn sweep() {
        for elevation in [25.0, 40.0, 60.0] {
            for azimuth in [0.0, 15.0, 30.0, 45.0, 55.0, 65.0, 75.0, -30.0, -55.0] {
                if let Ok(only) = std::env::var("SWEEP_ONLY")
                    && only != format!("{elevation},{azimuth}")
                {
                    continue;
                }
                let view = camera_view(azimuth, elevation);
                let result = detect(W, H, &render(&view, true), &DEFAULT_CORNERS);
                let text = match &result {
                    Ok(d) => {
                        // The best octave, as the user would pick it.
                        let shifted = (-3..=3)
                            .filter_map(|octaves| {
                                let corners = d.clone().shift(octaves, &d.corners)?;
                                Some((octaves, worst_key(&corners, &view)))
                            })
                            .min_by(|a, b| a.1.total_cmp(&b.1))
                            .unwrap();
                        format!(
                            "{} keys, worst {:.1} px, best octave shift {} → {:.1} px",
                            d.keys.len(),
                            worst_key(&d.corners, &view),
                            shifted.0,
                            shifted.1
                        )
                    }
                    Err(e) => format!("{e:?}"),
                };
                eprintln!("elevation {elevation:2} azimuth {azimuth:4}: {text}");
            }
        }
    }

    /// A real frame saved by the debug mode: `PIVIZ_DETECT_FRAME=path/frame.ppm cargo test
    /// saved_frame -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs PIVIZ_DETECT_FRAME"]
    fn saved_frame() {
        let path = std::env::var_os("PIVIZ_DETECT_FRAME").expect("PIVIZ_DETECT_FRAME");
        let data = std::fs::read(path).unwrap();
        let mut fields = data.splitn(4, |&b| b == b'\n');
        assert_eq!(fields.next(), Some(&b"P6"[..]));
        let size = std::str::from_utf8(fields.next().unwrap()).unwrap();
        let (w, h) = size.split_once(' ').unwrap();
        let (w, h): (u32, u32) = (w.parse().unwrap(), h.parse().unwrap());
        fields.next();
        let rgb = fields.next().unwrap();
        let rgba: Vec<u8> = rgb
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect();
        let found = detect(w, h, &rgba, &DEFAULT_CORNERS);
        match &found {
            Ok(d) => {
                let typical = median(&key_errors(d, &d.corners));
                eprintln!(
                    "{} keys, first {}, typical key error {typical:.1} work px, corners {:?}, \
                     focal {:?}",
                    d.keys.len(),
                    d.first,
                    d.corners,
                    d.focal
                );
            }
            Err(e) => eprintln!("{e:?}"),
        }
        assert!(found.is_ok());
    }
}
