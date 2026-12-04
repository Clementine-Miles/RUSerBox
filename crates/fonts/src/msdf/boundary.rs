//! Finds the effective nonzero-fill boundary of flattened glyph geometry.

use std::collections::HashSet;
use std::ops::{Add, Mul, Sub};

use super::{EdgeChannels, RasterEdge};
use crate::Point;

// The shader uses f32. Snap both sides of a crossing to the same endpoint
// when rebuilding the boundary, well below the curve approximation tolerance.
const SNAP: f64 = 1_000_000.0;
const EPS: f64 = 1e-9;

#[derive(Clone, Copy)]
struct Point64(f64, f64);

impl Point64 {
    fn dot(self, other: Self) -> f64 {
        self.0 * other.0 + self.1 * other.1
    }

    fn cross(self, other: Self) -> f64 {
        self.0 * other.1 - self.1 * other.0
    }

    fn quantize(self) -> [i64; 2] {
        [
            (self.0 * SNAP).round() as i64,
            (self.1 * SNAP).round() as i64,
        ]
    }
}

impl From<Point> for Point64 {
    fn from(point: Point) -> Self {
        Self(f64::from(point.x), f64::from(point.y))
    }
}

impl Add for Point64 {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self(self.0 + other.0, self.1 + other.1)
    }
}

impl Sub for Point64 {
    type Output = Self;

    fn sub(self, other: Self) -> Self {
        Self(self.0 - other.0, self.1 - other.1)
    }
}

impl Mul<f64> for Point64 {
    type Output = Self;

    fn mul(self, scale: f64) -> Self {
        Self(self.0 * scale, self.1 * scale)
    }
}

#[derive(Clone, Copy)]
struct Line {
    a: Point64,
    b: Point64,
    d: Point64,
    squared: f64,
}

impl Line {
    fn at(self, t: f64) -> Point64 {
        if t == 1.0 {
            self.b
        } else {
            self.a + self.d * t
        }
    }

    fn distance_squared(self, point: Point64) -> f64 {
        let offset = point - self.a;
        let t = (offset.dot(self.d) / self.squared).clamp(0.0, 1.0);
        let delta = offset - self.d * t;
        delta.dot(delta)
    }
}

pub(super) fn normalize(edges: Vec<RasterEdge>, max_edges: usize) -> Option<Vec<RasterEdge>> {
    let lines: Vec<_> = edges
        .iter()
        .map(|edge| {
            let [a, b] = edge.points.map(Point64::from);
            let d = b - a;
            Line {
                a,
                b,
                d,
                squared: d.dot(d),
            }
        })
        .collect();
    let mut splits = vec![Vec::new(); lines.len()];
    let mut budget = max_edges.checked_sub(lines.len())?;
    for (i, &line) in lines.iter().enumerate() {
        for (j, &other) in lines.iter().enumerate().skip(i + 1) {
            let delta = other.a - line.a;
            let cross = line.d.cross(other.d);
            if cross.abs() > EPS * (line.squared * other.squared).sqrt() {
                let t = delta.cross(other.d) / cross;
                let u = delta.cross(line.d) / cross;
                if in_segment(t) && in_segment(u) {
                    insert_split(&mut splits[i], t, &mut budget)?;
                    insert_split(&mut splits[j], u, &mut budget)?;
                }
            } else if delta.cross(line.d).abs() <= EPS * line.squared.sqrt() {
                // Coincident intervals can enter or leave the fill independently
                // at either original endpoint.
                for endpoint in [other.a, other.b] {
                    insert_split(
                        &mut splits[i],
                        (endpoint - line.a).dot(line.d) / line.squared,
                        &mut budget,
                    )?;
                }
                for endpoint in [line.a, line.b] {
                    insert_split(
                        &mut splits[j],
                        (endpoint - other.a).dot(other.d) / other.squared,
                        &mut budget,
                    )?;
                }
            }
        }
    }
    let mut changed = splits.iter().any(|points| !points.is_empty());
    let mut boundary = Vec::with_capacity(lines.len());
    let mut seen = HashSet::with_capacity(lines.len());
    for (line, points) in lines.iter().zip(splits) {
        let mut start = 0.0;
        for end in points.into_iter().chain(std::iter::once(1.0)) {
            let middle = line.at((start + end) * 0.5);
            let length = line.squared.sqrt();
            // Keep both probes inside this interval and away from any
            // unrelated contour. Coincident edges are crossed together.
            let mut limit = (length * (end - start) * 0.125).min(0.01);
            for &other in &lines {
                let distance = other.distance_squared(middle);
                if distance > EPS * EPS && distance < limit * limit {
                    limit = distance.sqrt() * 0.25;
                }
            }
            let normal = Point64(-line.d.1, line.d.0) * (limit / length);
            let left = filled(middle + normal, &lines);
            let right = filled(middle - normal, &lines);
            if left == right {
                changed = true;
            } else {
                // Rebuild with a uniform orientation around the filled region.
                let mut endpoints = [line.at(start).quantize(), line.at(end).quantize()];
                if right {
                    endpoints.swap(0, 1);
                }
                if endpoints[0] != endpoints[1] && seen.insert(endpoints) {
                    boundary.push(RasterEdge {
                        points: endpoints.map(|[x, y]| Point {
                            x: (x as f64 / SNAP) as f32,
                            y: (y as f64 / SNAP) as f32,
                        }),
                        tangents: [[0.0; 2]; 2],
                        channels: EdgeChannels::All,
                    });
                } else {
                    changed = true;
                }
            }
            start = end;
        }
    }
    // Preserve edge colors and curve tangents for ordinary MSDF shapes. An
    // altered boundary uses a monochrome distance computed by the same GPU pass.
    Some(if changed { boundary } else { edges })
}

fn in_segment(t: f64) -> bool {
    (-EPS..=1.0 + EPS).contains(&t)
}

fn insert_split(points: &mut Vec<f64>, t: f64, budget: &mut usize) -> Option<()> {
    if t > EPS && t < 1.0 - EPS {
        let index = points.partition_point(|&before| before < t - EPS);
        if points
            .get(index)
            .is_none_or(|&after| (after - t).abs() > EPS)
        {
            *budget = budget.checked_sub(1)?;
            points.insert(index, t);
        }
    }
    Some(())
}

fn filled(point: Point64, lines: &[Line]) -> bool {
    let mut winding = 0i32;
    for line in lines {
        let side = line.d.cross(point - line.a);
        if line.a.1 <= point.1 && line.b.1 > point.1 && side > 0.0 {
            winding += 1;
        } else if line.a.1 > point.1 && line.b.1 <= point.1 && side < 0.0 {
            winding -= 1;
        }
    }
    winding != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rectangle(left: f32, right: f32, bottom: f32, top: f32) -> [RasterEdge; 4] {
        let corners = [
            Point { x: left, y: bottom },
            Point {
                x: right,
                y: bottom,
            },
            Point { x: right, y: top },
            Point { x: left, y: top },
        ];
        std::array::from_fn(|index| RasterEdge {
            points: [corners[index], corners[(index + 1) % 4]],
            tangents: [[0.0; 2]; 2],
            channels: EdgeChannels::Cyan,
        })
    }

    #[test]
    fn overlap_keeps_union_boundary_and_opposite_winding_preserves_hole() {
        let edges = [rectangle(0.0, 4.0, 0.0, 4.0), rectangle(2.0, 6.0, 0.0, 4.0)].concat();
        let union = normalize(edges, 32).unwrap();
        assert_eq!(union.len(), 8);
        assert!(union.iter().all(|edge| {
            let [a, b] = edge.points;
            edge.channels == EdgeChannels::All && (a.y == b.y || a.x == 0.0 || a.x == 6.0)
        }));

        let hole = rectangle(1.0, 3.0, 1.0, 3.0).map(|mut edge| {
            edge.points.reverse();
            edge
        });
        let ring = normalize([rectangle(0.0, 4.0, 0.0, 4.0), hole].concat(), 32).unwrap();
        assert_eq!(ring.len(), 8);
        assert!(ring.iter().all(|edge| edge.channels == EdgeChannels::Cyan));
    }
}
