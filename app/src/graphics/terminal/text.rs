#[cfg(target_os = "android")]
use std::{cell::RefCell, path::PathBuf};
use std::{collections::HashMap, sync::Arc};

use ruserbox_fonts::msdf::{DEFAULT_SMOOTH_TURN_RADIANS, color_outline};
use ruserbox_fonts::{
    Edge, FontFace, GlyphId, GlyphScaler, OutlineScale, Point, RunDirection, shape_cluster,
};

use super::{FIELD_RANGE, MAX_OUTLINE_EDGES, OUTLINE_PPEM, TILE};
use crate::graphics::context::Result;

const BUNDLED: &[u8] =
    include_bytes!("../../../../assets/fonts/JetBrainsMonoNLNerdFontMono-Regular.ttf");
const MAX_CLUSTERS: usize = 2048;
const MAX_GLYPHS_PER_CLUSTER: usize = 12;

#[cfg(target_os = "android")]
const MAX_FALLBACK_BYTES: usize = 64 * 1024 * 1024;
#[cfg(target_os = "android")]
const MAX_FACES: usize = 6;

#[cfg(target_os = "android")]
thread_local! {
    // The maintenance worker owns the matcher, independently of the renderer handoff.
    static MATCHER: RefCell<Option<crate::FontMatcher>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Glyph {
    pub face: u8,
    pub id: u32,
}

#[derive(Clone, Copy)]
pub(super) struct Positioned {
    pub glyph: Glyph,
    pub offset: [f32; 2],
    pub advance: f32,
}

struct Face {
    font: FontFace,
    scaler: GlyphScaler,
}

impl Face {
    fn new(font: FontFace) -> Result<Self> {
        let scaler = font.scaler(OutlineScale::Pixels(OUTLINE_PPEM))?;
        Ok(Self { font, scaler })
    }

    fn shape(&self, index: u8, text: &str) -> Option<Arc<[Positioned]>> {
        let shaped = shape_cluster(std::slice::from_ref(&self.font), text, RunDirection::Auto)
            .ok()
            .flatten()?;
        if shaped.glyphs.is_empty() || shaped.glyphs.len() > MAX_GLYPHS_PER_CLUSTER {
            return None;
        }
        // Only outline glyphs can be drawn in the monochrome atlas. Keep
        // zero-advance controls, and substitute a placeholder for bitmap-only text.
        let mut has_outline = false;
        for glyph in &shaped.glyphs {
            if self.scaler.has_outline(glyph.id) {
                has_outline = true;
            } else if glyph.advance != [0, 0] {
                return None;
            }
        }
        if !has_outline {
            return None;
        }
        let scale = OUTLINE_PPEM / f32::from(self.font.units_per_em());
        Some(
            shaped
                .glyphs
                .into_iter()
                .map(|glyph| Positioned {
                    glyph: Glyph {
                        face: index,
                        id: glyph.id.to_u32(),
                    },
                    offset: [
                        glyph.offset[0] as f32 * scale,
                        -(glyph.offset[1] as f32) * scale,
                    ],
                    advance: glyph.advance[0] as f32 * scale,
                })
                .collect(),
        )
    }
}

pub(super) struct Fonts {
    faces: Vec<Face>,
    clusters: HashMap<Box<str>, Arc<[Positioned]>>,
    #[cfg(target_os = "android")]
    fallback: Vec<crate::AndroidFont>,
    #[cfg(target_os = "android")]
    fallback_files: HashMap<PathBuf, ruserbox_fonts::FontData>,
    #[cfg(target_os = "android")]
    fallback_bytes: usize,
}

impl Fonts {
    pub fn new() -> Result<Self> {
        Ok(Self {
            faces: vec![Face::new(FontFace::new(BUNDLED, 0)?)?],
            clusters: HashMap::new(),
            #[cfg(target_os = "android")]
            fallback: Vec::new(),
            #[cfg(target_os = "android")]
            fallback_files: HashMap::new(),
            #[cfg(target_os = "android")]
            fallback_bytes: 0,
        })
    }

    pub fn shape(&mut self, cluster: &str) -> Arc<[Positioned]> {
        if let Some(run) = self.clusters.get(cluster) {
            return run.clone();
        }
        let primary = &self.faces[0];
        let mut run = primary.shape(0, cluster);
        #[cfg(target_os = "android")]
        if run.is_none() {
            run = self.fallback(cluster);
        }
        if run.is_none() {
            run = self.faces[0].shape(0, "□");
        }
        let run = run.unwrap_or_default();
        if self.clusters.len() == MAX_CLUSTERS {
            self.clusters.clear();
        }
        self.clusters.insert(cluster.into(), run.clone());
        run
    }

    #[cfg(target_os = "android")]
    fn fallback(&mut self, cluster: &str) -> Option<Arc<[Positioned]>> {
        let font = MATCHER.with_borrow_mut(|matcher| {
            if matcher.is_none() {
                *matcher = crate::FontMatcher::new(400, false, None).ok();
            }
            matcher.as_mut()?.match_cluster(cluster).ok().flatten()
        })?;
        if let Some(index) = self
            .fallback
            .iter()
            .position(|saved| saved.same_face(&font))
        {
            return self.faces[index + 1].shape((index + 1) as u8, cluster);
        }
        if self.faces.len() >= MAX_FACES {
            return None;
        }
        let (data, bytes) = match self.fallback_files.get(font.path()) {
            Some(data) => (data.clone(), 0),
            None => font
                .read_limited(MAX_FALLBACK_BYTES - self.fallback_bytes)
                .ok()?,
        };
        let new = Face::new(font.face(data.clone()).ok()?).ok()?;
        let run = new.shape(self.faces.len() as u8, cluster);
        if bytes != 0 {
            self.fallback_files.insert(font.path().to_owned(), data);
            self.fallback_bytes += bytes;
        }
        self.faces.push(new);
        self.fallback.push(font);
        run
    }

    pub fn outline(&self, glyph: Glyph) -> Option<Field> {
        let outline = self.faces[usize::from(glyph.face)]
            .scaler
            .outline(GlyphId::new(glyph.id))
            .ok()??;
        let colored =
            color_outline(&outline, DEFAULT_SMOOTH_TURN_RADIANS, MAX_OUTLINE_EDGES).ok()?;
        let mut segments = Vec::new();
        for edge in colored.edges() {
            flatten(edge.edge, u32::from(edge.channels.bits()), &mut segments)?;
        }
        if segments.is_empty() {
            return None;
        }

        let mut min = [f32::INFINITY; 2];
        let mut max = [f32::NEG_INFINITY; 2];
        for line in &segments {
            for point in [
                [line.points[0], line.points[1]],
                [line.points[2], line.points[3]],
            ] {
                for axis in 0..2 {
                    min[axis] = min[axis].min(point[axis]);
                    max[axis] = max[axis].max(point[axis]);
                }
            }
        }
        let margin = FIELD_RANGE + 1.0;
        let offset = min.map(|p| (p - margin).floor());
        let extent = std::array::from_fn(|i| (max[i] + margin - offset[i]).ceil() as u32);
        if extent.iter().any(|side| !(2..=TILE).contains(side)) {
            return None;
        }
        for line in &mut segments {
            for (i, p) in line.points.iter_mut().enumerate() {
                *p -= offset[i % 2];
            }
        }
        Some(Field {
            offset,
            extent,
            segments,
        })
    }
}

pub(super) struct Field {
    pub offset: [f32; 2],
    pub extent: [u32; 2],
    pub segments: Vec<Segment>,
}

#[derive(Clone, Copy)]
pub(super) struct Segment {
    pub points: [f32; 4],
    // Internal subdivision vertices have no tangent extension.
    pub tangents: [f32; 4],
    pub channels: u32,
}

fn flatten(edge: Edge, channels: u32, segments: &mut Vec<Segment>) -> Option<()> {
    let [first, tail @ ..] = edge.points() else {
        return None;
    };
    if edge
        .points()
        .iter()
        .any(|p| !p.x.is_finite() || !p.y.is_finite() || p.x.abs() > 4096.0 || p.y.abs() > 4096.0)
    {
        return None;
    }
    // At the fixed atlas size, subdivide until the control polygon is close
    // to its chord. A hard recursion and outline limit bound adversarial fonts.
    let start = segments.len();
    flatten_bezier(*first, tail, channels, 0, segments)?;
    if segments.len() > start {
        let [ax, ay] = edge.endpoint_direction(true);
        let [bx, by] = edge.endpoint_direction(false);
        segments[start].tangents[..2].copy_from_slice(&[ax as f32, -ay as f32]);
        segments.last_mut()?.tangents[2..].copy_from_slice(&[bx as f32, -by as f32]);
    }
    Some(())
}

fn flatten_bezier(
    first: Point,
    tail: &[Point],
    channels: u32,
    depth: u8,
    output: &mut Vec<Segment>,
) -> Option<()> {
    let &last = tail.last()?;
    let delta = Point {
        x: last.x - first.x,
        y: last.y - first.y,
    };
    let magnitude = delta.x.hypot(delta.y);
    let flat = tail[..tail.len() - 1].iter().all(|point| {
        let from = Point {
            x: point.x - first.x,
            y: point.y - first.y,
        };
        if magnitude < 0.01 {
            return from.x.hypot(from.y) <= 0.2;
        }
        let projected =
            ((from.x * delta.x + from.y * delta.y) / (magnitude * magnitude)).clamp(0.0, 1.0);
        (from.x - projected * delta.x).hypot(from.y - projected * delta.y) <= 0.2
    });
    if flat || depth == 6 {
        if first != last {
            if output.len() == MAX_OUTLINE_EDGES {
                return None;
            }
            output.push(Segment {
                points: [first.x, -first.y, last.x, -last.y],
                tangents: [0.0; 4],
                channels,
            });
        }
        return Some(());
    }

    match *tail {
        [b, c] => {
            let ab = midpoint(first, b);
            let bc = midpoint(b, c);
            let half = midpoint(ab, bc);
            flatten_bezier(first, &[ab, half], channels, depth + 1, output)?;
            flatten_bezier(half, &[bc, c], channels, depth + 1, output)
        }
        [b, c, d] => {
            let ab = midpoint(first, b);
            let bc = midpoint(b, c);
            let cd = midpoint(c, d);
            let abc = midpoint(ab, bc);
            let bcd = midpoint(bc, cd);
            let half = midpoint(abc, bcd);
            flatten_bezier(first, &[ab, abc, half], channels, depth + 1, output)?;
            flatten_bezier(half, &[bcd, cd, d], channels, depth + 1, output)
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
