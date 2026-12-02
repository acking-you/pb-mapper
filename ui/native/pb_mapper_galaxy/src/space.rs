//! The scene's space: 3-D points, the orbits' tilt, and the camera that
//! projects them, clipping what crosses its near plane into runs.
use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct V3 {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) z: f64,
}

impl V3 {
    pub(super) const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }
    pub(super) fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
    pub(super) fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
    pub(super) fn mul(self, k: f64) -> Self {
        Self::new(self.x * k, self.y * k, self.z * k)
    }
    pub(super) fn dot(self, o: Self) -> f64 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    pub(super) fn cross(self, o: Self) -> Self {
        Self::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }
    pub(super) fn length(self) -> f64 {
        self.dot(self).sqrt()
    }
    pub(super) fn unit(self) -> Self {
        let l = self.length();
        if l == 0.0 { self } else { self.mul(1.0 / l) }
    }
    pub(super) fn lerp(self, o: Self, t: f64) -> Self {
        self.add(o.sub(self).mul(t))
    }
}

/// [p] rotated by [tilt] around the in-plane axis at angle [axis]
/// (Rodrigues' rotation around k = (cos axis, 0, sin axis)).
pub(super) fn tilt_around(p: V3, axis: f64, tilt: f64) -> V3 {
    let k = V3::new(axis.cos(), 0.0, axis.sin());
    let (cos, sin) = (tilt.cos(), tilt.sin());
    p.mul(cos)
        .add(k.cross(p).mul(sin))
        .add(k.mul(k.dot(p) * (1.0 - cos)))
}

/// [p] turned by [angle] around the disk's axis.
pub(super) fn turned(p: V3, angle: f64) -> V3 {
    let (c, s) = (angle.cos(), angle.sin());
    V3::new(p.x * c - p.z * s, p.y, p.x * s + p.z * c)
}

pub(super) fn ease_out(t: f64) -> f64 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// One projected point.
#[derive(Clone, Copy, Debug)]
pub(super) struct Projected {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) scale: f64,
    pub(super) depth: f64,
}

/// The view of one frame: world points to screen points.
pub(super) struct Camera {
    pub(super) eye: V3,
    pub(super) forward: V3,
    pub(super) right: V3,
    pub(super) up: V3,
    pub(super) cx: f64,
    pub(super) cy: f64,
    pub(super) focal: f64,
}

impl Camera {
    pub(super) fn new(frame: &Frame) -> Self {
        let dir = V3::new(
            frame.tilt.cos() * frame.yaw.sin(),
            frame.tilt.sin(),
            frame.tilt.cos() * frame.yaw.cos(),
        );
        let eye = frame.target.add(dir.mul(frame.distance));
        let forward = frame.target.sub(eye).unit();
        let right = forward.cross(V3::new(0.0, 1.0, 0.0)).unit();
        let up = right.cross(forward);
        Self {
            eye,
            forward,
            right,
            up,
            cx: frame.width / 2.0,
            cy: frame.height * 0.52,
            focal: frame.width.min(frame.height) * 0.92,
        }
    }

    /// [p] on screen, or nothing behind the camera.
    pub(super) fn at(&self, p: V3) -> Option<Projected> {
        let v = p.sub(self.eye);
        let depth = v.dot(self.forward);
        if depth < 0.2 {
            return None;
        }
        let s = self.focal / depth;
        Some(Projected {
            x: self.cx + v.dot(self.right) * s,
            y: self.cy - v.dot(self.up) * s,
            scale: s,
            depth,
        })
    }

    /// Project where a segment crossing the camera's near plane enters it.
    pub(super) fn near_intersection(&self, a: V3, b: V3) -> Projected {
        let a = a.sub(self.eye);
        let b = b.sub(self.eye);
        let (da, db) = (a.dot(self.forward), b.dot(self.forward));
        let v = a.lerp(b, (0.2 - da) / (db - da));
        let scale = self.focal / 0.2;
        Projected {
            x: self.cx + v.dot(self.right) * scale,
            y: self.cy - v.dot(self.up) * scale,
            scale,
            depth: 0.2,
        }
    }
}

/// Stream projected runs into the caller's output, backfilling their counts.
pub(super) fn runs(camera: &Camera, steps: usize, point: impl Fn(usize) -> V3, out: &mut Out) {
    let total = out.hole();
    let (mut runs, mut count, mut points) = (0, None, 0);
    let mut previous: Option<(V3, bool)> = None;
    for i in 0..=steps {
        let world = point(i);
        let projected = camera.at(world);
        if let Some((prior, visible)) = previous
            && visible != projected.is_some()
        {
            let p = camera.near_intersection(prior, world);
            if count.is_none() {
                count = Some(out.hole());
                points = 0;
                runs += 1;
            }
            out.push(p.x);
            out.push(p.y);
            points += 1;
        }
        match projected {
            None => {
                if let Some(at) = count.take() {
                    out.fill(at, points as f64);
                }
            }
            Some(p) => {
                if count.is_none() {
                    count = Some(out.hole());
                    points = 0;
                    runs += 1;
                }
                out.push(p.x);
                out.push(p.y);
                points += 1;
            }
        }
        previous = Some((world, projected.is_some()));
    }
    if let Some(at) = count {
        out.fill(at, points as f64);
    }
    out.fill(total, runs as f64);
}
