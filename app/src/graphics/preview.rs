//! Shaped application title for the development display.
use std::sync::Arc;

use ash::vk;
use ruserbox_fonts::{Edge, FontFace, OutlineScale, Point, RunDirection};

use super::{
    context::{Context, Result},
    sdf::{GlyphField, MAX_EDGES},
};

pub(super) fn title(ctx: Arc<Context>) -> Result<GlyphField> {
    const BUNDLED: &[u8] =
        include_bytes!("../../../assets/fonts/JetBrainsMonoNLNerdFontMono-Regular.ttf");
    const SIZE: f32 = 22.0;
    let font = FontFace::new(BUNDLED.to_vec(), 0)?;
    let scale = SIZE / f32::from(font.units_per_em());
    let scaler = font.scaler(OutlineScale::Pixels(SIZE))?;
    let mut left = 9.0;
    let mut contour = Vec::new();
    for glyph in font.shape("RUSerBox", RunDirection::LeftToRight)? {
        let x = left + glyph.offset[0] as f32 * scale;
        let y = 31.0 - glyph.offset[1] as f32 * scale;
        if let Some(outline) = scaler.outline(glyph.id)? {
            for edge in outline.edges() {
                flatten(edge, x, y, &mut contour)?;
            }
        }
        left += glyph.advance[0] as f32 * scale;
    }
    let area = vk::Extent2D {
        width: left.ceil() as u32 + 9,
        height: 40,
    };
    GlyphField::new(ctx, area, &contour)
}

fn flatten(edge: &Edge, x: f32, y: f32, contour: &mut Vec<[f32; 4]>) -> Result<()> {
    let project = |p: Point| [x + p.x, y - p.y];
    let mut start = project(edge.points()[0]);
    // The immutable bundled title is small at this fixed scale. A general atlas
    // needs a measured, scale-dependent curve error bound.
    let steps = if matches!(edge, Edge::Line(_)) { 1 } else { 8 };
    if contour.len() + steps > MAX_EDGES {
        return Err("bundled title exceeds the SDF contour budget".into());
    }
    for step in 1..=steps {
        let t = step as f32 / steps as f32;
        let point = match *edge {
            Edge::Line([_, end]) => end,
            Edge::Quadratic([a, b, c]) => mix(mix(a, b, t), mix(b, c, t), t),
            Edge::Cubic([a, b, c, d]) => {
                let ab = mix(a, b, t);
                let bc = mix(b, c, t);
                let cd = mix(c, d, t);
                mix(mix(ab, bc, t), mix(bc, cd, t), t)
            }
        };
        let end = project(point);
        contour.push([start[0], start[1], end[0], end[1]]);
        start = end;
    }
    Ok(())
}

fn mix(a: Point, b: Point, t: f32) -> Point {
    Point {
        x: a.x + (b.x - a.x) * t,
        y: a.y + (b.y - a.y) * t,
    }
}
