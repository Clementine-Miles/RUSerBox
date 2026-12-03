use skrifa::{DrawnMetrics, PathSink};

use crate::FontError;

// A complete glyph must fit within the outline budget before it is exposed to
// the renderer. Fontations also bounds the work of expanding font programs.
const MAX_OUTLINE_EDGES: usize = 65_536;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// A directed edge. Points are ordered from start to end with any intermediate
/// control points in between.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edge {
    Line([Point; 2]),
    Quadratic([Point; 3]),
    Cubic([Point; 4]),
}

impl Edge {
    pub fn points(&self) -> &[Point] {
        match self {
            Self::Line(points) => points,
            Self::Quadratic(points) => points,
            Self::Cubic(points) => points,
        }
    }

    /// Unit tangent in contour order at the requested endpoint.
    pub fn endpoint_direction(&self, start: bool) -> [f64; 2] {
        let points = self.points();
        let last = points.len() - 1;
        for offset in 1..=last {
            // Repeated endpoint controls use the first nonzero derivative.
            let (from, to) = if start {
                (points[0], points[offset])
            } else {
                (points[last - offset], points[last])
            };
            if from != to {
                let dx = f64::from(to.x) - f64::from(from.x);
                let dy = f64::from(to.y) - f64::from(from.y);
                let length = dx.hypot(dy);
                return [dx / length, dy / length];
            }
        }
        [0.0; 2]
    }
}

/// Closed contours in the font's y-up coordinate system. The direction and
/// order of contours are preserved to support nonzero winding.
#[derive(Debug)]
pub struct GlyphOutline {
    edges: Vec<Edge>,
    contour_ends: Vec<usize>,
    /// The advance reported by the outline draw, including any applied hints.
    pub drawn_advance: Option<f32>,
    /// The left side bearing reported by the outline draw.
    pub drawn_bearing: Option<f32>,
    pub has_overlaps: bool,
}

impl GlyphOutline {
    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    pub fn contours(&self) -> impl ExactSizeIterator<Item = &[Edge]> {
        let mut start = 0;
        self.contour_ends.iter().map(move |&end| {
            let contour = &self.edges[start..end];
            start = end;
            contour
        })
    }
}

#[derive(Default)]
pub(crate) struct OutlineBuilder {
    edges: Vec<Edge>,
    contour_ends: Vec<usize>,
    active: Option<ActiveContour>,
    error: Option<FontError>,
}

struct ActiveContour {
    start: Point,
    current: Point,
    first_edge: usize,
}

impl OutlineBuilder {
    pub(crate) fn finish(self, metrics: DrawnMetrics) -> Result<GlyphOutline, FontError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        if self.active.is_some() {
            return Err(FontError::InvalidOutline);
        }
        Ok(GlyphOutline {
            edges: self.edges,
            contour_ends: self.contour_ends,
            drawn_advance: metrics.h_advance,
            drawn_bearing: metrics.x_bearing,
            has_overlaps: metrics.has_overlaps,
        })
    }

    fn append_edge(&mut self, to: Point, make_edge: impl FnOnce(Point, Point) -> Edge) {
        if self.error.is_some() {
            return;
        }
        let Some(contour) = self.active.as_mut() else {
            self.error = Some(FontError::InvalidOutline);
            return;
        };

        let from = contour.current;
        let edge = make_edge(from, to);
        let points = edge.points();
        if points.iter().any(|&point| !point.is_finite()) {
            self.error = Some(FontError::InvalidOutline);
            return;
        }
        contour.current = to;

        // A curve may have coincident endpoints and still have geometry.
        if points.iter().all(|&point| point == from) {
            return;
        }
        if self.edges.len() == MAX_OUTLINE_EDGES {
            self.error = Some(FontError::OutlineBudget);
            return;
        }
        self.edges.push(edge);
    }
}

impl PathSink for OutlineBuilder {
    fn move_to(&mut self, x: f32, y: f32) {
        if self.error.is_some() {
            return;
        }
        let point = Point { x, y };
        if self.active.is_some() || !point.is_finite() {
            self.error = Some(FontError::InvalidOutline);
            return;
        }
        self.active = Some(ActiveContour {
            start: point,
            current: point,
            first_edge: self.edges.len(),
        });
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.append_edge(Point { x, y }, |from, to| Edge::Line([from, to]));
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.append_edge(Point { x, y }, |from, to| {
            Edge::Quadratic([from, Point { x: cx, y: cy }, to])
        });
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.append_edge(Point { x, y }, |from, to| {
            Edge::Cubic([from, Point { x: cx0, y: cy0 }, Point { x: cx1, y: cy1 }, to])
        });
    }

    fn close(&mut self) {
        if self.error.is_some() {
            return;
        }
        let Some(contour) = self.active.as_ref() else {
            self.error = Some(FontError::InvalidOutline);
            return;
        };
        let first_edge = contour.first_edge;
        let Point { x, y } = contour.start;
        self.line_to(x, y);
        self.active = None;
        if first_edge < self.edges.len() {
            self.contour_ends.push(self.edges.len());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discards_empty_edges_and_closes_nonempty_contours() {
        let mut builder = OutlineBuilder::default();
        builder.move_to(0.0, 0.0);
        builder.line_to(0.0, 0.0);
        builder.close();
        builder.move_to(0.0, 0.0);
        builder.quad_to(1.0, 1.0, 0.0, 0.0);
        builder.line_to(3.0, 0.0);
        builder.close();
        let outline = builder.finish(DrawnMetrics::default()).unwrap();

        assert_eq!(outline.contours().len(), 1);
        assert_eq!(outline.edges().len(), 3);
        assert!(matches!(outline.edges()[0], Edge::Quadratic(_)));
        assert_eq!(
            outline.edges()[2],
            Edge::Line([Point { x: 3.0, y: 0.0 }, Point { x: 0.0, y: 0.0 }])
        );
    }

    #[test]
    fn rejects_nonfinite_unclosed_and_oversized_outlines() {
        let mut builder = OutlineBuilder::default();
        builder.move_to(0.0, 0.0);
        builder.quad_to(f32::INFINITY, 0.0, 2.0, 2.0);
        builder.close();
        assert!(matches!(
            builder.finish(DrawnMetrics::default()),
            Err(FontError::InvalidOutline)
        ));

        let mut builder = OutlineBuilder::default();
        builder.move_to(0.0, 0.0);
        builder.line_to(1.0, 0.0);
        assert!(matches!(
            builder.finish(DrawnMetrics::default()),
            Err(FontError::InvalidOutline)
        ));

        let mut builder = OutlineBuilder::default();
        builder.move_to(0.0, 0.0);
        for index in 0..=MAX_OUTLINE_EDGES {
            builder.line_to((index % 2) as f32 + 1.0, 0.0);
        }
        assert_eq!(builder.edges.len(), MAX_OUTLINE_EDGES);
        assert!(matches!(
            builder.finish(DrawnMetrics::default()),
            Err(FontError::OutlineBudget)
        ));
    }
}
