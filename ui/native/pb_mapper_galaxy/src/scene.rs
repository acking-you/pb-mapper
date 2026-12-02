//! The scene the UI encodes when it changes (its layout is in the crate
//! docs), decoded into storage kept across frames.
use super::*;

/// One system's star: this computer, or the relay server.
#[derive(Clone, Copy, Debug)]
pub(super) struct System {
    pub(super) position: V3,
    /// This computer, drawn as the larger star.
    pub(super) home: bool,
    pub(super) online: bool,
    pub(super) first: usize,
    pub(super) count: usize,
    /// Its label's size (always the strong style).
    pub(super) label: (f64, f64),
}

/// One planet orbiting its system: a tunnel on this computer, or a service
/// registered on the relay.
#[derive(Clone, Copy, Debug)]
pub(super) struct Planet {
    pub(super) system: usize,
    pub(super) ring: i64,
    pub(super) radius: f64,
    pub(super) phase: f64,
    pub(super) period: f64,
    pub(super) size: f64,
    pub(super) tilt_axis: f64,
    pub(super) tilt: f64,
    /// When it appeared (it spirals out of its star), or NaN.
    pub(super) appeared: f64,
    /// When its status last changed (a ripple crosses it), or NaN.
    pub(super) rippled: f64,
    /// Its label's size in the base and the strong style.
    pub(super) label: (f64, f64),
    pub(super) strong: (f64, f64),
}

impl Planet {
    pub(super) fn offset_at(&self, t: f64) -> V3 {
        let angle = self.phase + (t / self.period) * PI * 2.0;
        let flat = V3::new(angle.cos() * self.radius, 0.0, angle.sin() * self.radius);
        tilt_around(flat, self.tilt_axis, self.tilt)
    }
}

/// One layer of background stars.
#[derive(Clone, Debug)]
pub(super) struct StarLayer {
    pub(super) parallax: f64,
    /// Per bucket: its twinkle phase and interleaved unit x, y.
    pub(super) buckets: Vec<(f64, std::ops::Range<usize>)>,
}

/// The decoded scene (its layout is in the crate docs). The star coordinates
/// stay in the caller's buffer.
pub(super) struct Scene<'a> {
    pub(super) systems: &'a [System],
    pub(super) planets: &'a [Planet],
    pub(super) links: &'a [Link],
    pub(super) layers: &'a [StarLayer],
    pub(super) stars: &'a [f64],
}

/// Decoding storage reused on each rendering thread. Nested star buckets are
/// kept across frames too; the caller's star coordinates are never retained.
#[derive(Default)]
pub(super) struct DecodedScene {
    pub(super) systems: Vec<System>,
    pub(super) planets: Vec<Planet>,
    pub(super) links: Vec<Link>,
    pub(super) layers: Vec<StarLayer>,
}

impl DecodedScene {
    pub(super) fn trim(&mut self) {
        let bytes = self.systems.capacity() * std::mem::size_of::<System>()
            + self.planets.capacity() * std::mem::size_of::<Planet>()
            + self.links.capacity() * std::mem::size_of::<Link>()
            + self.layers.capacity() * std::mem::size_of::<StarLayer>()
            + self
                .layers
                .iter()
                .map(|layer| {
                    layer.buckets.capacity() * std::mem::size_of::<(f64, std::ops::Range<usize>)>()
                })
                .sum::<usize>();
        if bytes > SCRATCH_LIMIT_BYTES {
            *self = Self::default();
        }
    }
}

/// A live tunnel: from a planet to a body.
#[derive(Clone, Copy, Debug)]
pub(super) struct Link {
    /// The planet it starts from.
    pub(super) from: usize,
    /// Systems first, then planets: a system's star, or a planet.
    pub(super) to: usize,
    pub(super) direct: bool,
}

pub(super) const SYSTEM_FIELDS: usize = 9;

pub(super) const PLANET_FIELDS: usize = 14;

pub(super) fn count(value: f64, limit: usize) -> Option<usize> {
    (value.is_finite() && value >= 0.0 && value.fract() == 0.0 && value <= limit as f64)
        .then_some(value as usize)
}

/// Reads a buffer's fields in order.
pub(super) struct Fields<'a> {
    pub(super) raw: &'a [f64],
    pub(super) at: usize,
}

impl<'a> Fields<'a> {
    pub(super) fn take(&mut self, n: usize) -> Option<&'a [f64]> {
        let slice = self.raw.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(slice)
    }

    /// The next `N` fields, for the caller to destructure: a pattern of the
    /// wrong length does not compile.
    pub(super) fn take_array<const N: usize>(&mut self) -> Option<&'a [f64; N]> {
        self.take(N)?.try_into().ok()
    }
}

impl<'a> Scene<'a> {
    /// Decodes `raw`, or nothing when it is malformed.
    pub(super) fn decode(raw: &'a [f64], storage: &'a mut DecodedScene) -> Option<Self> {
        let DecodedScene {
            systems,
            planets,
            links,
            layers,
        } = storage;
        systems.clear();
        planets.clear();
        links.clear();
        let mut fields = Fields { raw, at: 0 };
        let &[version, n_systems, n_planets, n_links, n_layers] = fields.take_array()?;
        if version != VERSION {
            return None;
        }
        let limit = raw.len();
        let (n_systems, n_planets) = (count(n_systems, limit)?, count(n_planets, limit)?);
        let (n_links, n_layers) = (count(n_links, limit)?, count(n_layers, limit)?);
        for _ in 0..n_systems {
            let &[x, y, z, home, online, first, len, label_width, label_height] =
                fields.take_array::<SYSTEM_FIELDS>()?;
            systems.push(System {
                position: V3::new(x, y, z),
                home: home != 0.0,
                online: online != 0.0,
                first: count(first, n_planets)?,
                count: count(len, n_planets)?,
                label: (label_width, label_height),
            });
        }
        for _ in 0..n_planets {
            let &[
                system,
                ring,
                radius,
                phase,
                period,
                size,
                tilt_axis,
                tilt,
                appeared,
                rippled,
                label_width,
                label_height,
                strong_width,
                strong_height,
            ] = fields.take_array::<PLANET_FIELDS>()?;
            planets.push(Planet {
                system: count(system, n_systems.checked_sub(1)?)?,
                ring: ring as i64,
                radius,
                phase,
                period,
                size,
                tilt_axis,
                tilt,
                appeared,
                rippled,
                label: (label_width, label_height),
                strong: (strong_width, strong_height),
            });
        }
        if systems.iter().any(|s| s.first + s.count > n_planets) {
            return None;
        }
        for _ in 0..n_links {
            let &[from, to, direct] = fields.take_array()?;
            links.push(Link {
                from: count(from, n_planets.checked_sub(1)?)?,
                to: count(to, (n_systems + n_planets).checked_sub(1)?)?,
                direct: direct != 0.0,
            });
        }
        for index in 0..n_layers {
            let &[parallax, n_buckets] = fields.take_array()?;
            let n_buckets = count(n_buckets, limit)?;
            if index == layers.len() {
                layers.push(StarLayer {
                    parallax,
                    buckets: Vec::new(),
                });
            }
            let layer = &mut layers[index];
            layer.parallax = parallax;
            layer.buckets.clear();
            for _ in 0..n_buckets {
                let &[phase, points] = fields.take_array()?;
                let points = count(points, limit)?;
                let start = fields.at;
                fields.take(points.checked_mul(2)?)?;
                layer.buckets.push((phase, start..fields.at));
            }
        }
        Some(Self {
            systems,
            planets,
            links,
            layers: &layers[..n_layers],
            stars: raw,
        })
    }
}
