//! Geometry in metres, using a flat projection that is accurate at city scale.

const M_PER_DEG_LAT: f64 = 111_195.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub lat: f64,
    pub lon: f64,
}

impl Point {
    pub fn is_plausible(&self) -> bool {
        self.lat.abs() <= 90.0
            && self.lon.abs() <= 180.0
            && (self.lat.abs() > 0.01 || self.lon.abs() > 0.01)
    }
    /// Offset in metres (east, north) from `self` to `other`.
    fn offset(&self, other: &Point) -> (f64, f64) {
        let k = self.lat.to_radians().cos();
        ((other.lon - self.lon) * M_PER_DEG_LAT * k, (other.lat - self.lat) * M_PER_DEG_LAT)
    }
    pub fn distance(&self, other: &Point) -> f64 {
        let (x, y) = self.offset(other);
        x.hypot(y)
    }
}

/// A box around a point: (min_lat, max_lat, min_lon, max_lon).
pub fn bounds(center: Point, radius_m: f64) -> (f64, f64, f64, f64) {
    let dlat = radius_m / M_PER_DEG_LAT;
    let dlon = dlat / center.lat.to_radians().cos().max(0.01);
    (center.lat - dlat, center.lat + dlat, center.lon - dlon, center.lon + dlon)
}

#[derive(Debug, Clone, Copy)]
pub struct Projection {
    pub along: f64,
    pub off: f64,
}

#[derive(Debug, Clone, Default)]
pub struct Shape {
    points: Vec<Point>,
    along: Vec<f64>,
}

impl Shape {
    pub fn new(points: Vec<Point>) -> Self {
        let mut along = Vec::with_capacity(points.len());
        let mut total = 0.0;
        for (i, p) in points.iter().enumerate() {
            if i > 0 {
                total += points[i - 1].distance(p);
            }
            along.push(total);
        }
        Shape { points, along }
    }

    pub fn points(&self) -> &[Point] {
        &self.points
    }
    pub fn along(&self) -> &[f64] {
        &self.along
    }
    pub fn length(&self) -> f64 {
        self.along.last().copied().unwrap_or(0.0)
    }

    /// The nearest point of every segment.
    fn projections(&self, p: Point) -> impl Iterator<Item = Projection> + '_ {
        self.points.windows(2).zip(self.along.windows(2)).map(move |(seg, along)| {
            let (dx, dy) = seg[0].offset(&seg[1]);
            let (px, py) = seg[0].offset(&p);
            let len2 = dx * dx + dy * dy;
            let t = if len2 > 0.0 { ((px * dx + py * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
            Projection {
                along: along[0] + t * (along[1] - along[0]),
                off: (px - t * dx).hypot(py - t * dy),
            }
        })
    }

    /// Best projection by distance off the line plus a caller-supplied penalty
    /// for its position along the line. The penalty is what disambiguates
    /// routes that loop or double back along the same street.
    pub fn locate(&self, p: Point, penalty: impl Fn(f64) -> f64) -> Option<Projection> {
        self.projections(p)
            .map(|proj| (proj.off + penalty(proj.along), proj))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, proj)| proj)
    }

    pub fn point_at(&self, along: f64) -> Option<Point> {
        let last = *self.points.last()?;
        let i = self.along.partition_point(|&d| d <= along);
        if i == 0 {
            return self.points.first().copied();
        }
        if i >= self.points.len() {
            return Some(last);
        }
        let (a, b) = (self.points[i - 1], self.points[i]);
        let t = (along - self.along[i - 1]) / (self.along[i] - self.along[i - 1]);
        Some(Point { lat: a.lat + t * (b.lat - a.lat), lon: a.lon + t * (b.lon - a.lon) })
    }

    /// Compass bearing of travel in degrees.
    pub fn bearing_at(&self, along: f64) -> Option<f64> {
        let a = self.point_at((along - 15.0).max(0.0))?;
        let b = self.point_at((along + 15.0).min(self.length()))?;
        let (x, y) = a.offset(&b);
        (x.hypot(y) > 1.0).then(|| x.atan2(y).to_degrees().rem_euclid(360.0))
    }

    /// Douglas-Peucker, for overview maps.
    pub fn simplified(&self, tolerance_m: f64) -> Vec<Point> {
        let n = self.points.len();
        if n < 3 {
            return self.points.clone();
        }
        let mut keep = vec![false; n];
        keep[0] = true;
        keep[n - 1] = true;
        let mut stack = vec![(0, n - 1)];
        while let Some((lo, hi)) = stack.pop() {
            let chord = Shape::new(vec![self.points[lo], self.points[hi]]);
            let worst = (lo + 1..hi)
                .map(|i| {
                    let off = chord.projections(self.points[i]).next().map_or(0.0, |p| p.off);
                    (i, off)
                })
                .max_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((i, off)) = worst
                && off > tolerance_m
            {
                keep[i] = true;
                stack.push((lo, i));
                stack.push((i, hi));
            }
        }
        self.points.iter().zip(keep).filter_map(|(p, k)| k.then_some(*p)).collect()
    }

    /// Compact storage: little-endian i32 microdegree pairs.
    pub fn to_blob(&self) -> Vec<u8> {
        self.points
            .iter()
            .flat_map(|p| [p.lat, p.lon])
            .flat_map(|v| ((v * 1e6).round() as i32).to_le_bytes())
            .collect()
    }

    pub fn from_blob(blob: &[u8]) -> Self {
        let values: Vec<f64> = blob
            .chunks_exact(4)
            .map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f64 / 1e6)
            .collect();
        Shape::new(values.chunks_exact(2).map(|c| Point { lat: c[0], lon: c[1] }).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(lat: f64, lon: f64) -> Point {
        Point { lat, lon }
    }

    #[test]
    fn locates_on_the_right_leg_of_an_out_and_back() {
        let shape = Shape::new(vec![p(51.0, -114.0), p(51.0, -113.9), p(51.0, -114.0)]);
        let bus = p(51.0001, -113.98);
        let out = shape.locate(bus, |d| d * 0.02).unwrap();
        let len = shape.length();
        let back = shape.locate(bus, |d| (len - d) * 0.02).unwrap();
        assert!((out.along + back.along - len).abs() < 1.0);
        assert!(out.along < len / 2.0 && out.off < 15.0);
    }

    #[test]
    fn blob_round_trip_and_interpolation() {
        let shape = Shape::new(vec![p(51.0, -114.0), p(51.01, -114.0)]);
        let back = Shape::from_blob(&shape.to_blob());
        assert!((back.length() - shape.length()).abs() < 0.5);
        let mid = back.point_at(back.length() / 2.0).unwrap();
        assert!((mid.lat - 51.005).abs() < 1e-6);
        assert_eq!(back.bearing_at(500.0).unwrap().round() as i32 % 360, 0);
    }

    #[test]
    fn simplification_keeps_corners() {
        let shape = Shape::new(vec![p(51.0, -114.0), p(51.0, -113.95), p(51.0, -113.9), p(51.1, -113.9)]);
        assert_eq!(shape.simplified(5.0).len(), 3);
    }
}
