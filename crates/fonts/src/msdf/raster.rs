use super::{DEFAULT_SMOOTH_TURN_RADIANS, EdgeChannels, boundary, color_outline};
use crate::{Edge, GlyphOutline, Point};

const MAX_CURVE_DEPTH: u8 = 8;
const FLATNESS_PX: f32 = 0.2;
const MAX_COORDINATE: f32 = 4096.0;

#[derive(Clone, Copy)]
pub struct RasterEdge {
    pub points: [Point; 2],
    pub tangents: [[f32; 2]; 2],
    pub channels: EdgeChannels,
}

/// Prepare edges for GPU distance-field generation at the outline's pixel scale.
/// Competing contours use a monochrome field over the effective filled boundary.
/// Returns `None` for geometry outside the caller's working budget.
pub fn raster_edges(outline: &GlyphOutline, max_edges: usize) -> Option<Vec<RasterEdge>> {
    let colored = || {
        let colored = color_outline(outline, DEFAULT_SMOOTH_TURN_RADIANS, max_edges).ok()?;
        let mut edges = Vec::new();
        for edge in colored.edges() {
            flatten(edge.edge, edge.channels, &mut edges, max_edges)?;
        }
        boundary::normalize(edges, max_edges)
    };
    colored().or_else(|| {
        // A color partition can exhaust the budget while the original
        // contour can still produce a monochrome field.
        let mut edges = Vec::new();
        for &edge in outline.edges() {
            flatten(edge, EdgeChannels::All, &mut edges, max_edges)?;
        }
        boundary::normalize(edges, max_edges)
    })
}

fn flatten(
    edge: Edge,
    channels: EdgeChannels,
    edges: &mut Vec<RasterEdge>,
    max_edges: usize,
) -> Option<()> {
    let (&first, tail) = edge.points().split_first()?;
    if edge
        .points()
        .iter()
        .any(|point| !(point.x.abs() <= MAX_COORDINATE && point.y.abs() <= MAX_COORDINATE))
    {
        return None;
    }
    let start = edges.len();
    flatten_bezier(first, tail, channels, 0, edges, max_edges)?;
    if edges.len() > start && channels != EdgeChannels::All {
        edges[start].tangents[0] = edge.endpoint_direction(true).map(|value| value as f32);
        edges.last_mut()?.tangents[1] = edge.endpoint_direction(false).map(|value| value as f32);
    }
    Some(())
}

fn flatten_bezier(
    first: Point,
    tail: &[Point],
    channels: EdgeChannels,
    depth: u8,
    output: &mut Vec<RasterEdge>,
    max_edges: usize,
) -> Option<()> {
    let &last = tail.last()?;
    let dx = last.x - first.x;
    let dy = last.y - first.y;
    let squared = dx * dx + dy * dy;
    let flat = tail[..tail.len() - 1].iter().all(|point| {
        let x = point.x - first.x;
        let y = point.y - first.y;
        if squared < 1e-4 {
            return x.hypot(y) <= FLATNESS_PX;
        }
        let projected = ((x * dx + y * dy) / squared).clamp(0.0, 1.0);
        (x - projected * dx).hypot(y - projected * dy) <= FLATNESS_PX
    });
    if flat {
        if first != last {
            if output.len() == max_edges {
                return None;
            }
            output.push(RasterEdge {
                points: [first, last],
                tangents: [[0.0; 2]; 2],
                channels,
            });
        }
        return Some(());
    }
    if depth == MAX_CURVE_DEPTH {
        return None;
    }
    match *tail {
        [b, c] => {
            let ab = midpoint(first, b);
            let bc = midpoint(b, c);
            let half = midpoint(ab, bc);
            flatten_bezier(first, &[ab, half], channels, depth + 1, output, max_edges)?;
            flatten_bezier(half, &[bc, c], channels, depth + 1, output, max_edges)
        }
        [b, c, d] => {
            let ab = midpoint(first, b);
            let bc = midpoint(b, c);
            let cd = midpoint(c, d);
            let abc = midpoint(ab, bc);
            let bcd = midpoint(bc, cd);
            let half = midpoint(abc, bcd);
            flatten_bezier(
                first,
                &[ab, abc, half],
                channels,
                depth + 1,
                output,
                max_edges,
            )?;
            flatten_bezier(half, &[bcd, cd, d], channels, depth + 1, output, max_edges)
        }
        _ => None,
    }
}

fn midpoint(a: Point, b: Point) -> Point {
    Point {
        x: (a.x + b.x) * 0.5,
        y: (a.y + b.y) * 0.5,
    }
}
