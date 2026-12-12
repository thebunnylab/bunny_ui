/// A point in single precision, the way Skia stores path geometry.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SkiaPoint {
    pub x: f32,
    pub y: f32,
}

impl SkiaPoint {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    fn lerp(self, other: Self, t: f32) -> Self {
        Self::new(
            self.x + (other.x - self.x) * t,
            self.y + (other.y - self.y) * t,
        )
    }

    fn mix(self, other: Self, t: f32) -> Self {
        Self::new(
            (other.x - self.x) * t + self.x,
            (other.y - self.y) * t + self.y,
        )
    }

    fn scale(self, factor: f32) -> Self {
        Self::new(self.x * factor, self.y * factor)
    }

    fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y)
    }

    pub(crate) fn dot(self, other: Self) -> f32 {
        self.x * other.x + self.y * other.y
    }

    pub(crate) fn cross(self, other: Self) -> f32 {
        self.x * other.y - self.y * other.x
    }

    pub(crate) fn length_squared(self) -> f32 {
        self.x * self.x + self.y * self.y
    }

    pub(crate) fn is_zero(self) -> bool {
        self.x == 0.0 && self.y == 0.0
    }

    pub(crate) fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }

    /// `SkPoint::setLength`: scaled in double precision, `None` when it collapses or overflows.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "Skia narrows the scaled vector"
    )]
    pub(crate) fn with_length(self, length: f32) -> Option<Self> {
        let (x, y) = (f64::from(self.x), f64::from(self.y));
        let scale = f64::from(length) / (x * x + y * y).sqrt();
        let scaled = Self::new((x * scale) as f32, (y * scale) as f32);
        (scaled.is_finite() && !scaled.is_zero()).then_some(scaled)
    }
}

impl std::ops::Add for SkiaPoint {
    type Output = Self;
    fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y)
    }
}

impl std::ops::Sub for SkiaPoint {
    type Output = Self;
    fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y)
    }
}

impl std::ops::Mul<f32> for SkiaPoint {
    type Output = Self;
    fn mul(self, factor: f32) -> Self {
        Self::new(self.x * factor, self.y * factor)
    }
}

impl std::ops::Neg for SkiaPoint {
    type Output = Self;
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y)
    }
}

const MAX_CONIC_TO_QUAD_POW2: u32 = 5;

/// Splits a conic into `2^pow2` quads sharing end points, as `SkAutoConicToQuads` does.
pub(crate) fn conic_to_quads(
    points: [SkiaPoint; 3],
    weight: f32,
    tolerance: f32,
) -> Vec<SkiaPoint> {
    if weight <= 0.0 {
        let middle = SkiaPoint::new(
            (points[0].x + points[2].x) * 0.5,
            (points[0].y + points[2].y) * 0.5,
        );
        return vec![points[0], middle, points[2]];
    }
    let conic = Conic { points, weight };
    let pow2 = conic.quad_pow2(tolerance);
    let mut out = Vec::with_capacity(1 + (2 << pow2));
    out.push(points[0]);
    if pow2 == MAX_CONIC_TO_QUAD_POW2 {
        let [first, second] = conic.chop();
        if first.points[1] == first.points[2] && second.points[0] == second.points[1] {
            out.extend([
                first.points[1],
                first.points[1],
                first.points[1],
                second.points[2],
            ]);
            return out;
        }
    }
    subdivide(conic, &mut out, pow2);
    if out.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
        let last = out.len() - 1;
        for point in &mut out[1..last] {
            *point = points[1];
        }
    }
    out
}

#[derive(Debug, Clone, Copy)]
struct Conic {
    points: [SkiaPoint; 3],
    weight: f32,
}

impl Conic {
    fn quad_pow2(&self, tolerance: f32) -> u32 {
        let finite = self
            .points
            .iter()
            .all(|p| p.x.is_finite() && p.y.is_finite());
        if tolerance < 0.0 || !finite || self.weight < 0.0 || !self.weight.is_finite() {
            return 0;
        }
        let a = self.weight - 1.0;
        let k = a / (4.0 * (2.0 + a));
        let [p0, p1, p2] = self.points;
        let x = k * (p0.x - 2.0 * p1.x + p2.x);
        let y = k * (p0.y - 2.0 * p1.y + p2.y);
        let mut error = (x * x + y * y).sqrt();
        let mut pow2 = 0;
        while pow2 < MAX_CONIC_TO_QUAD_POW2 {
            if error <= tolerance {
                break;
            }
            error *= 0.25;
            pow2 += 1;
        }
        pow2
    }

    /// `SkConic::chop` as Chrome builds it, with `SK_SUPPORT_LEGACY_CONIC_CHOP`.
    fn chop(&self) -> [Self; 2] {
        let scale = 1.0 / (1.0 + self.weight);
        let [p0, p1, p2] = self.points;
        let wp1 = p1.scale(self.weight);
        let middle = p0.add(wp1.add(wp1)).add(p2).scale(scale).scale(0.5);
        let weight = (0.5 + self.weight * 0.5).sqrt();
        [
            Self {
                points: [p0, p0.add(wp1).scale(scale), middle],
                weight,
            },
            Self {
                points: [middle, wp1.add(p2).scale(scale), p2],
                weight,
            },
        ]
    }
}

fn between(a: f32, b: f32, c: f32) -> bool {
    (a - b) * (c - b) <= 0.0
}

fn subdivide(conic: Conic, out: &mut Vec<SkiaPoint>, level: u32) {
    if level == 0 {
        out.extend([conic.points[1], conic.points[2]]);
        return;
    }
    let mut halves = conic.chop();
    let start_y = conic.points[0].y;
    let end_y = conic.points[2].y;
    if between(start_y, conic.points[1].y, end_y) {
        let mid_y = halves[0].points[2].y;
        if !between(start_y, mid_y, end_y) {
            let closer = if (mid_y - start_y).abs() < (mid_y - end_y).abs() {
                start_y
            } else {
                end_y
            };
            halves[0].points[2].y = closer;
            halves[1].points[0].y = closer;
        }
        if !between(start_y, halves[0].points[1].y, halves[0].points[2].y) {
            halves[0].points[1].y = start_y;
        }
        if !between(halves[1].points[0].y, halves[1].points[1].y, end_y) {
            halves[1].points[1].y = end_y;
        }
    }
    subdivide(halves[0], out, level - 1);
    subdivide(halves[1], out, level - 1);
}

fn valid_unit_divide(numer: f32, denom: f32) -> Option<f32> {
    let (numer, denom) = if numer < 0.0 {
        (-numer, -denom)
    } else {
        (numer, denom)
    };
    if denom == 0.0 || numer == 0.0 || numer >= denom {
        return None;
    }
    let ratio = numer / denom;
    if ratio.is_nan() || ratio == 0.0 {
        return None;
    }
    Some(ratio)
}

fn is_not_monotonic(a: f32, b: f32, c: f32) -> bool {
    let ab = a - b;
    let mut bc = b - c;
    if ab < 0.0 {
        bc = -bc;
    }
    ab == 0.0 || bc < 0.0
}

pub(crate) fn chop_quad_at(src: [SkiaPoint; 3], t: f32) -> [SkiaPoint; 5] {
    let p01 = src[0].lerp(src[1], t);
    let p12 = src[1].lerp(src[2], t);
    [src[0], p01, p01.lerp(p12, t), p12, src[2]]
}

/// Cuts a quad where its y turns, returning one or two quads monotonic in y.
pub(crate) fn chop_quad_at_y_extrema(src: [SkiaPoint; 3]) -> Vec<[SkiaPoint; 3]> {
    let swap = |p: SkiaPoint| SkiaPoint::new(p.y, p.x);
    chop_quad_at_x_extrema(src.map(swap))
        .into_iter()
        .map(|quad| quad.map(swap))
        .collect()
}

/// Cuts a quad where its x turns, returning one or two quads monotonic in x.
pub(crate) fn chop_quad_at_x_extrema(src: [SkiaPoint; 3]) -> Vec<[SkiaPoint; 3]> {
    let (a, mut b, c) = (src[0].x, src[1].x, src[2].x);
    if is_not_monotonic(a, b, c) {
        if let Some(t) = valid_unit_divide(a - b, a - b - b + c) {
            let mut dst = chop_quad_at(src, t);
            dst[1].x = dst[2].x;
            dst[3].x = dst[2].x;
            return vec![[dst[0], dst[1], dst[2]], [dst[2], dst[3], dst[4]]];
        }
        b = if (a - b).abs() < (b - c).abs() { a } else { c };
    }
    vec![[
        SkiaPoint::new(a, src[0].y),
        SkiaPoint::new(b, src[1].y),
        SkiaPoint::new(c, src[2].y),
    ]]
}

pub(crate) fn unit_quad_roots(a: f32, b: f32, c: f32) -> Vec<f32> {
    if a == 0.0 {
        return valid_unit_divide(-c, b).into_iter().collect();
    }
    let discriminant = f64::from(b) * f64::from(b) - 4.0 * f64::from(a) * f64::from(c);
    if discriminant < 0.0 {
        return Vec::new();
    }
    #[allow(
        clippy::cast_possible_truncation,
        reason = "Skia narrows the root to a float"
    )]
    let r = discriminant.sqrt() as f32;
    if !r.is_finite() {
        return Vec::new();
    }
    let q = if b < 0.0 {
        -(b - r) / 2.0
    } else {
        -(b + r) / 2.0
    };
    let mut roots: Vec<f32> = Vec::with_capacity(2);
    roots.extend(valid_unit_divide(q, a));
    roots.extend(valid_unit_divide(c, q));
    if roots.len() == 2 {
        if roots[0] > roots[1] {
            roots.swap(0, 1);
        } else if roots[0] == roots[1] {
            roots.pop();
        }
    }
    roots
}

pub(crate) fn chop_cubic_at(src: [SkiaPoint; 4], t: f32) -> [SkiaPoint; 7] {
    if t == 1.0 {
        return [src[0], src[1], src[2], src[3], src[3], src[3], src[3]];
    }
    let ab = src[0].mix(src[1], t);
    let bc = src[1].mix(src[2], t);
    let cd = src[2].mix(src[3], t);
    let abc = ab.mix(bc, t);
    let bcd = bc.mix(cd, t);
    let abcd = abc.mix(bcd, t);
    [src[0], ab, abc, abcd, bcd, cd, src[3]]
}

fn chop_cubic_twice(src: [SkiaPoint; 4], t0: f32, t1: f32) -> [SkiaPoint; 10] {
    if t1 == 1.0 {
        let first = chop_cubic_at(src, t0);
        return [
            first[0], first[1], first[2], first[3], first[4], first[5], first[6], src[3], src[3],
            src[3],
        ];
    }
    let at = |t: f32| {
        let ab = src[0].mix(src[1], t);
        let bc = src[1].mix(src[2], t);
        let cd = src[2].mix(src[3], t);
        let abc = ab.mix(bc, t);
        let bcd = bc.mix(cd, t);
        (ab, bc, cd, abc, bcd, abc.mix(bcd, t))
    };
    let (ab0, _, _, abc0, bcd0, abcd0) = at(t0);
    let (_, _, cd1, abc1, bcd1, abcd1) = at(t1);
    let middle0 = abc0.mix(bcd0, t1);
    let middle1 = abc1.mix(bcd1, t0);
    [
        src[0], ab0, abc0, abcd0, middle0, middle1, abcd1, bcd1, cd1, src[3],
    ]
}

/// `SkChopCubicAt` at sorted `ts`: the cubics between them, two cuts at a time, each later
/// cut placed on what the earlier ones left.
pub(crate) fn chop_cubic_at_values(src: [SkiaPoint; 4], ts: &[f32]) -> Vec<[SkiaPoint; 4]> {
    let mut out = Vec::with_capacity(ts.len() + 1);
    let mut rest = src;
    let unit = |t: f32, last: f32| ((t - last) / (1.0 - last)).clamp(0.0, 1.0);
    let mut i = 0;
    while i + 1 < ts.len() {
        let (mut t0, mut t1) = (ts[i], ts[i + 1]);
        if i != 0 {
            (t0, t1) = (unit(t0, ts[i - 1]), unit(t1, ts[i - 1]));
        }
        let cut = chop_cubic_twice(rest, t0, t1);
        out.push([cut[0], cut[1], cut[2], cut[3]]);
        out.push([cut[3], cut[4], cut[5], cut[6]]);
        rest = [cut[6], cut[7], cut[8], cut[9]];
        i += 2;
    }
    if i < ts.len() {
        let t = if i == 0 {
            ts[i]
        } else {
            unit(ts[i], ts[i - 1])
        };
        let cut = chop_cubic_at(rest, t);
        out.push([cut[0], cut[1], cut[2], cut[3]]);
        rest = [cut[3], cut[4], cut[5], cut[6]];
    }
    out.push(rest);
    out
}

/// Cuts a cubic where its y turns, returning up to three cubics monotonic in y.
pub(crate) fn chop_cubic_at_y_extrema(src: [SkiaPoint; 4]) -> Vec<[SkiaPoint; 4]> {
    let swap = |p: SkiaPoint| SkiaPoint::new(p.y, p.x);
    chop_cubic_at_x_extrema(src.map(swap))
        .into_iter()
        .map(|cubic| cubic.map(swap))
        .collect()
}

/// Where a cubic monotonic in this coordinate reaches `target`, solved in double precision.
#[allow(
    clippy::cast_possible_truncation,
    reason = "the root goes back to a float t"
)]
pub(crate) fn mono_cubic_root(coords: [f32; 4], target: f32) -> Option<f32> {
    let [a, b, c, d] = coords.map(f64::from);
    let eval = |t: f64| {
        let u = 1.0 - t;
        u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d
            - f64::from(target)
    };
    let (mut low, mut high) = (0.0f64, 1.0f64);
    let (f_low, f_high) = (eval(low), eval(high));
    if f_low == 0.0 {
        return Some(0.0);
    }
    if f_low.signum() == f_high.signum() {
        return None;
    }
    for _ in 0..64 {
        let middle = 0.5 * (low + high);
        if eval(middle).signum() == f_low.signum() {
            low = middle;
        } else {
            high = middle;
        }
    }
    Some((0.5 * (low + high)) as f32)
}

/// Cuts a cubic where its x turns, returning up to three cubics monotonic in x.
pub(crate) fn chop_cubic_at_x_extrema(src: [SkiaPoint; 4]) -> Vec<[SkiaPoint; 4]> {
    let (a, b, c, d) = (src[0].x, src[1].x, src[2].x, src[3].x);
    let big_a = d - a + 3.0 * (b - c);
    let big_b = 2.0 * (a - b - b + c);
    let big_c = b - a;
    let roots = unit_quad_roots(big_a, big_b, big_c);
    match roots.as_slice() {
        [t] => {
            let mut dst = chop_cubic_at(src, *t);
            dst[2].x = dst[3].x;
            dst[4].x = dst[3].x;
            vec![
                [dst[0], dst[1], dst[2], dst[3]],
                [dst[3], dst[4], dst[5], dst[6]],
            ]
        }
        [t0, t1] => {
            let mut dst = chop_cubic_twice(src, *t0, *t1);
            dst[2].x = dst[3].x;
            dst[4].x = dst[3].x;
            dst[5].x = dst[6].x;
            dst[7].x = dst[6].x;
            vec![
                [dst[0], dst[1], dst[2], dst[3]],
                [dst[3], dst[4], dst[5], dst[6]],
                [dst[6], dst[7], dst[8], dst[9]],
            ]
        }
        _ => vec![src],
    }
}
