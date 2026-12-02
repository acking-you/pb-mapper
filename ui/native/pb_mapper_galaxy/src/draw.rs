//! The frame's layers in drawing order: the background stars, the plane's
//! glow and guides, the systems far to near with their orbits and planets,
//! the links, and the labels placed where they do not overlap.
use super::*;

/// A body drawn this frame, in drawing order, for the labels.
pub(super) struct Hit {
    pub(super) body: usize,
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) radius: f64,
}

pub(super) fn extent(scene: &Scene, system: &System) -> f64 {
    let planets = &scene.planets[system.first..system.first + system.count];
    if planets.is_empty() {
        0.4
    } else {
        planets
            .iter()
            .map(|p| p.radius)
            .fold(f64::NEG_INFINITY, f64::max)
            + 0.2
    }
}

pub(super) fn orbit_point(
    p: Projected,
    core_depth: f64,
    back: &mut scratch::Runs,
    front: &mut scratch::Runs,
    run: &mut Option<(bool, usize)>,
) {
    let behind = p.depth > core_depth;
    match *run {
        Some((side, at)) if side == behind => {
            let list = if side { &mut *back } else { &mut *front };
            list.push(at, (p.x, p.y));
        }
        _ => {
            let previous = run.and_then(|(side, at)| {
                let list = if side { &*back } else { &*front };
                list.last(at)
            });
            let list = if behind { &mut *back } else { &mut *front };
            *run = Some((behind, list.begin(previous, (p.x, p.y))));
        }
    }
}

/// The most guide circles the plane draws. A scene the app lays out reaches a
/// few hundred units at most, well inside it; past it, a scene with an
/// enormous or infinite coordinate still costs a bounded frame.
pub(super) const MAX_GUIDES: usize = 1024;

pub(super) fn plane(scene: &Scene, camera: &Camera, out: &mut Out, circle: &[(f64, f64); 97]) {
    if scene.systems.is_empty() {
        for _ in 0..6 {
            out.push(0.0);
        }
        out.push(0.0);
        return;
    }
    let mut reach: f64 = 3.0;
    for system in scene.systems {
        reach = reach.max(system.position.length() + extent(scene, system));
    }
    // A soft glow over the plane.
    let (mut l, mut t, mut r, mut b) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    let mut visible = 0;
    for i in 0..48 {
        let a = i as f64 / 48.0 * PI * 2.0;
        if let Some(p) = camera.at(V3::new(a.cos() * reach, 0.0, a.sin() * reach)) {
            l = l.min(p.x);
            t = t.min(p.y);
            r = r.max(p.x);
            b = b.max(p.y);
            visible += 1;
        }
    }
    if visible > 8 {
        let shortest = (r - l).min(b - t);
        let inset = shortest * 0.12;
        for value in [
            1.0,
            l + inset,
            t + inset,
            r - inset,
            b - inset,
            shortest * 0.22,
        ] {
            out.push(value);
        }
    } else {
        for _ in 0..6 {
            out.push(0.0);
        }
    }
    // Guide circles fading outwards.
    let guides = out.hole();
    let mut n = 0;
    let mut r = 2.6;
    while r < reach && n < MAX_GUIDES {
        out.push(1.0 - r / (reach * 1.15));
        runs(
            camera,
            96,
            |i| {
                let (x, z) = circle[i];
                V3::new(x * r, 0.0, z * r)
            },
            out,
        );
        n += 1;
        r += 2.6;
    }
    out.fill(guides, n as f64);
}

/// Whether body `body` (of system `system`) stays bright while something is
/// selected.
pub(super) fn lit(scene: &Scene, frame: &Frame, body: usize, system: usize) -> bool {
    let selected = frame.selected;
    if selected == -1 {
        return true;
    }
    if selected == body as i64 || selected == system as i64 {
        return true;
    }
    let s = &scene.systems[system];
    let n = scene.systems.len() as i64;
    body == system && selected >= n + s.first as i64 && selected < n + (s.first + s.count) as i64
}

pub(super) fn fade(frame: &Frame, depth: f64) -> f64 {
    let reference = frame.distance;
    (1.25 - (depth - reference) / (reference * 1.6)).clamp(0.42, 1.0)
}

pub(super) fn systems(
    scene: &Scene,
    frame: &Frame,
    camera: &Camera,
    out: &mut Out,
    scratch: &mut Scratch,
) {
    let Scratch {
        ordered,
        hits,
        back,
        front,
        placed,
        circle,
        ..
    } = scratch;
    ordered.clear();
    ordered.extend(
        scene
            .systems
            .iter()
            .enumerate()
            .filter_map(|(i, s)| camera.at(s.position).map(|p| (i, p))),
    );
    ordered.sort_unstable_by(|a, b| b.1.depth.total_cmp(&a.1.depth).then(a.0.cmp(&b.0)));
    let n_systems = scene.systems.len();
    hits.clear();
    out.push(ordered.len() as f64);
    for &(index, core) in ordered.iter() {
        let system = &scene.systems[index];
        let online = system.online;
        let base = (if online { 1.0 } else { 0.45 })
            * (if lit(scene, frame, index, index) {
                1.0
            } else {
                0.3
            })
            * fade(frame, core.depth);
        let breath = if frame.still {
            1.0
        } else {
            1.0 + 0.04 * (frame.time * 0.9 + system.position.x).sin()
        };
        let ceiling = if system.home {
            26.0
        } else if online {
            15.0
        } else {
            11.0
        };
        let radius =
            ((if system.home { 0.22 } else { 0.15 }) * core.scale).clamp(3.0, ceiling) * breath;
        for value in [index as f64, core.x, core.y, radius, core.depth, base] {
            out.push(value);
        }
        // One orbit per ring, split at the star so the front half covers it.
        let planets = &scene.planets[system.first..system.first + system.count];
        back.clear();
        front.clear();
        for (i, ring) in planets.iter().enumerate() {
            if planets[..i].iter().any(|p| p.ring == ring.ring) {
                continue;
            }
            let mut run: Option<(bool, usize)> = None;
            let mut previous: Option<(V3, bool)> = None;
            for &(x, z) in circle.iter() {
                let local = tilt_around(
                    V3::new(x * ring.radius, 0.0, z * ring.radius),
                    ring.tilt_axis,
                    ring.tilt,
                );
                let world = system.position.add(local);
                let projected = camera.at(world);
                if let Some((prior, visible)) = previous
                    && visible != projected.is_some()
                {
                    orbit_point(
                        camera.near_intersection(prior, world),
                        core.depth,
                        back,
                        front,
                        &mut run,
                    );
                }
                previous = Some((world, projected.is_some()));
                let Some(p) = projected else {
                    run = None;
                    continue;
                };
                orbit_point(p, core.depth, back, front, &mut run);
            }
        }
        back.write(out);
        front.write(out);
        // Planets where they are drawn now.
        let count = out.hole();
        placed.clear();
        for (offset, planet) in planets.iter().enumerate() {
            let p = system.first + offset;
            let appear = if frame.still || planet.appeared.is_nan() {
                1.0
            } else {
                ease_out((frame.time - planet.appeared) / 1.6)
            };
            let orbit = planet.offset_at(frame.orbit_time());
            // A new planet spirals out of its star.
            let local = if appear >= 1.0 {
                orbit
            } else {
                turned(orbit, (1.0 - appear) * PI).mul(appear).add(V3::new(
                    0.0,
                    0.25 * (1.0 - appear),
                    0.0,
                ))
            };
            let Some(at) = camera.at(system.position.add(local)) else {
                continue;
            };
            let opacity = (if online { 1.0 } else { 0.45 })
                * (if lit(scene, frame, n_systems + p, index) {
                    1.0
                } else {
                    0.3
                })
                * fade(frame, at.depth)
                * appear;
            let radius = (planet.size * at.scale).clamp(2.5, 13.0) * (0.4 + 0.6 * appear);
            let ripple = if frame.still || planet.rippled.is_nan() {
                -1.0
            } else {
                let t = (frame.time - planet.rippled) / 1.4;
                if t >= 1.0 { -1.0 } else { t }
            };
            let behind = at.depth > core.depth;
            for value in [
                p as f64,
                at.x,
                at.y,
                radius,
                at.depth,
                opacity,
                ripple,
                f64::from(u8::from(behind)),
            ] {
                out.push(value);
            }
            placed.push((n_systems + p, at, radius, behind));
        }
        out.fill(count, placed.len() as f64);
        // Hits in drawing order: planets behind, the star, planets in front.
        for &(body, at, radius, behind) in placed.iter() {
            if behind {
                hits.push(Hit {
                    body,
                    x: at.x,
                    y: at.y,
                    radius,
                });
            }
        }
        hits.push(Hit {
            body: index,
            x: core.x,
            y: core.y,
            radius: radius * 1.6,
        });
        for &(body, at, radius, behind) in placed.iter() {
            if !behind {
                hits.push(Hit {
                    body,
                    x: at.x,
                    y: at.y,
                    radius,
                });
            }
        }
    }
}

/// Each live tunnel as a raised quadratic curve from its planet to the body it
/// ends at, with three particles travelling along it: faster on a direct one.
pub(super) fn links(scene: &Scene, frame: &Frame, camera: &Camera, out: &mut Out) {
    let count = out.hole();
    let mut n = 0;
    let planet_at = |index: usize| {
        let p = &scene.planets[index];
        scene.systems[p.system]
            .position
            .add(p.offset_at(frame.orbit_time()))
    };
    for (index, link) in scene.links.iter().enumerate() {
        let from = planet_at(link.from);
        let to = match link.to.checked_sub(scene.systems.len()) {
            Some(planet) => planet_at(planet),
            None => scene.systems[link.to].position,
        };
        let rise = to.sub(from).length() * 0.42 + 0.4;
        let control = from.lerp(to, 0.5).add(V3::new(0.0, rise, 0.0));
        let at = |t: f64| {
            from.mul((1.0 - t) * (1.0 - t))
                .add(control.mul(2.0 * (1.0 - t) * t))
                .add(to.mul(t * t))
        };
        // A near-plane crossing ends one visible run instead of joining it to
        // a later one across the camera. All storage is bounded on the stack.
        let mut points = [(0.0, 0.0); 65];
        let mut ranges = [(0, 0); 33];
        let (mut len, mut start, mut runs) = (0, 0, 0);
        let mut previous: Option<(V3, bool)> = None;
        for i in 0..=32 {
            let world = at(i as f64 / 32.0);
            let projected = camera.at(world);
            if let Some((prior, visible)) = previous
                && visible != projected.is_some()
            {
                let p = camera.near_intersection(prior, world);
                points[len] = (p.x, p.y);
                len += 1;
            }
            if let Some(p) = projected {
                points[len] = (p.x, p.y);
                len += 1;
            } else if len > start {
                if len - start >= 2 {
                    ranges[runs] = (start, len);
                    runs += 1;
                }
                start = len;
            }
            previous = Some((world, projected.is_some()));
        }
        if len - start >= 2 {
            ranges[runs] = (start, len);
            runs += 1;
        }
        if runs == 0 {
            continue;
        }
        let speed = if link.direct { 0.34 } else { 0.22 };
        let mut particles = [(0.0, 0.0); 3];
        let mut len = 0;
        for k in 0..3 {
            let t = if frame.still {
                (k + 1) as f64 / 4.0
            } else {
                (frame.time * speed + k as f64 / 3.0).rem_euclid(1.0)
            };
            if let Some(p) = camera.at(at(t)) {
                particles[len] = (p.x, p.y);
                len += 1;
            }
        }
        for (i, &(start, end)) in ranges[..runs].iter().enumerate() {
            out.push(index as f64);
            out.points(&points[start..end]);
            out.points(if i + 1 == runs {
                &particles[..len]
            } else {
                &[]
            });
            n += 1;
        }
    }
    out.fill(count, n as f64);
}

pub(super) fn stars(scene: &Scene, frame: &Frame, out: &mut Out) {
    let (w, h) = (frame.width, frame.height);
    for layer in scene.layers {
        let shift_x = (frame.yaw / (PI * 2.0)) * w * layer.parallax * 2.2;
        let shift_y = (frame.tilt - 0.52) * h * layer.parallax * 0.6;
        for (b, (phase, range)) in layer.buckets.iter().enumerate() {
            let twinkle = if frame.still {
                0.8
            } else {
                0.7 + 0.3 * (frame.time * (0.6 + b as f64 * 0.23) + phase).sin()
            };
            out.push(twinkle);
            let units = &scene.stars[range.clone()];
            out.push((units.len() / 2) as f64);
            for unit in units.as_chunks::<2>().0 {
                out.push((unit[0] * w + shift_x).rem_euclid(w));
                out.push((unit[1] * h + shift_y).rem_euclid(h));
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Rect {
    pub(super) l: f64,
    pub(super) t: f64,
    pub(super) r: f64,
    pub(super) b: f64,
}

impl Rect {
    pub(super) fn overlaps(&self, o: &Rect) -> bool {
        !(self.r <= o.l || o.r <= self.l || self.b <= o.t || o.b <= self.t)
    }
}

pub(super) fn labels(scene: &Scene, frame: &Frame, out: &mut Out, scratch: &mut Scratch) {
    let Scratch {
        hits,
        label_order: order,
        label_stars: stars,
        label_rects: placed,
        ..
    } = scratch;
    let n_systems = scene.systems.len();
    let emphasized =
        |body: usize| [frame.selected, frame.hovered, frame.focused].contains(&(body as i64));
    let rank = |hit: &Hit| {
        if emphasized(hit.body) {
            3
        } else if hit.body < n_systems {
            2
        } else {
            1
        }
    };
    order.clear();
    order.extend(0..hits.len());
    // Stable: equals keep their drawing order.
    order.sort_unstable_by(|&a, &b| {
        rank(&hits[b])
            .cmp(&rank(&hits[a]))
            .then(hits[b].radius.total_cmp(&hits[a].radius))
            .then(a.cmp(&b))
    });
    // Stars are obstacles: a planet's label never lies over one.
    stars.clear();
    stars.extend(hits.iter().filter(|h| h.body < n_systems).map(|h| Rect {
        l: h.x - h.radius * 0.7,
        t: h.y - h.radius * 0.7,
        r: h.x + h.radius * 0.7,
        b: h.y + h.radius * 0.7,
    }));
    placed.clear();
    let count = out.hole();
    let mut shown = 0;
    let mut n = 0;
    for &i in order.iter() {
        let hit = &hits[i];
        let system = hit.body < n_systems;
        let emphasis = emphasized(hit.body);
        if !emphasis && !system && hit.radius < 5.0 {
            continue;
        }
        if shown >= 28 && !emphasis {
            break;
        }
        let strong = system || emphasis;
        let (w, h) = if system {
            scene.systems[hit.body].label
        } else {
            let planet = &scene.planets[hit.body - n_systems];
            if strong { planet.strong } else { planet.label }
        };
        let (x, y) = (
            hit.x - w / 2.0,
            hit.y + hit.radius + if system { 8.0 } else { 5.0 },
        );
        let rect = Rect {
            l: x - 3.0,
            t: y - 3.0,
            r: x + w + 3.0,
            b: y + h + 3.0,
        };
        if !emphasis
            && (placed.iter().any(|p| rect.overlaps(p))
                || (!system && stars.iter().any(|s| rect.overlaps(s))))
        {
            continue;
        }
        if rect.r < 0.0 || rect.l > frame.width || rect.t > frame.height {
            continue;
        }
        placed.push(rect);
        for value in [hit.body as f64, f64::from(u8::from(strong)), x, y] {
            out.push(value);
        }
        shown += 1;
        n += 1;
    }
    out.fill(count, n as f64);
}
