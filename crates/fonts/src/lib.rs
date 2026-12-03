//! Font face, shaping, and vector outlines for the terminal renderer.
//!
//! Callers supply font bytes and divide text into shaping runs. The resulting
//! glyph advances and offsets are visual positions in the font's coordinate
//! space. The terminal grid continues to own cell occupancy.

#![forbid(unsafe_code)]

pub mod msdf;
mod outline;

use std::fmt;

use harfrust::{Buffer, ClusterLevel, Direction, Feature, ShapeOptions, ShaperFont};
use skrifa::{DrawMemory, Font, HintOptions, ScalerFont};

pub use outline::{Edge, GlyphOutline, Point};
pub use skrifa::font::variation::Axis;
pub use skrifa::font::{Blob as FontData, NormalizedCoord};
pub use skrifa::{GlyphId, Tag};

/// Upper bound for the UTF-8 input to a single shaping run.
pub const MAX_RUN_BYTES: usize = 4_096;

/// Maximum number of injected face candidates tried for a cluster.
pub const MAX_FALLBACK_FACES: usize = 16;

/// One face from an OpenType font or font collection, at a variation location.
#[derive(Clone)]
pub struct FontFace {
    font: Font,
    face_index: u32,
}

impl FontFace {
    /// Selects a face from bundled bytes or bytes supplied by the platform.
    pub fn new(data: impl Into<FontData>, face_index: u32) -> Result<Self, FontError> {
        let font = Font::new(data.into(), face_index)
            .filter(|font| font.units_per_em() > 0 && font.num_glyphs() > 0)
            .ok_or(FontError::InvalidFace(face_index))?;
        Ok(Self { font, face_index })
    }

    pub fn face_index(&self) -> u32 {
        self.face_index
    }

    pub fn units_per_em(&self) -> u16 {
        self.font.units_per_em()
    }

    pub fn variation_axes(&self) -> impl Iterator<Item = Axis> + '_ {
        self.font.axes().iter()
    }

    /// Creates another instance of this face using the supplied design values.
    ///
    /// Unspecified axes use their defaults. Fontations ignores unknown axes
    /// and clamps values to each axis's supported range.
    pub fn with_variations(&self, values: &[(Tag, f32)]) -> Result<Self, FontError> {
        if values.iter().any(|(_, value)| !value.is_finite()) {
            return Err(FontError::InvalidVariationValue);
        }
        Ok(Self {
            font: self.font.instance_builder().variations(values).build(),
            face_index: self.face_index,
        })
    }

    /// The actual normalized coordinates shared by shaping and outline drawing.
    /// An empty slice represents the default location.
    pub fn normalized_coords(&self) -> &[NormalizedCoord] {
        self.font.normalized_coords()
    }

    /// Shapes one UTF-8 run in font units. A run should have a single script
    /// and direction. Clusters are UTF-8 byte offsets into this run.
    ///
    /// Optional ligatures are disabled. Required script shaping, including
    /// mark positioning, remains enabled. A missing glyph has ID zero.
    pub fn shape(
        &self,
        text: &str,
        direction: RunDirection,
    ) -> Result<Vec<ShapedGlyph>, FontError> {
        let features = [b"liga", b"clig", b"dlig", b"hlig", b"calt"]
            .map(|tag| Feature::new(Tag::new(tag), 0, ..));
        self.shape_text(text, direction, &features, false)
    }

    fn shape_text(
        &self,
        text: &str,
        direction: RunDirection,
        features: &[Feature],
        require_variation_selectors: bool,
    ) -> Result<Vec<ShapedGlyph>, FontError> {
        if text.len() > MAX_RUN_BYTES {
            return Err(FontError::RunTooLong(text.len()));
        }
        if text.is_empty() {
            return Ok(Vec::new());
        }

        let mut buffer = Buffer::new();
        buffer.set_cluster_level(ClusterLevel::MonotoneGraphemes);
        if require_variation_selectors {
            buffer.set_not_found_variation_selector_glyph(Some(GlyphId::NOTDEF.to_u32()));
        }
        buffer.set_direction(match direction {
            RunDirection::Auto => Direction::Invalid,
            RunDirection::LeftToRight => Direction::LeftToRight,
            RunDirection::RightToLeft => Direction::RightToLeft,
        });
        buffer.push_str(text);
        buffer.guess_segment_properties();

        let font = ShaperFont::new(&self.font);
        harfrust::shape(&font, &mut buffer, ShapeOptions::new().features(features))
            .map_err(FontError::Shape)?;
        // HarfRust also signals allocation and shaping budget failures here.
        // Propagating the failure prevents a partial run from reaching the UI.
        if !buffer.allocation_successful() {
            return Err(FontError::ShapeBudget);
        }

        Ok(buffer
            .glyph_infos()
            .iter()
            .zip(buffer.glyph_positions())
            .map(|(info, position)| ShapedGlyph {
                id: GlyphId::new(info.glyph_id),
                cluster: info.cluster,
                advance: [position.x_advance, position.y_advance],
                offset: [position.x_offset, position.y_offset],
            })
            .collect())
    }

    /// Prepares a scaler that can be reused for this face, size, and hinting.
    pub fn scaler(&self, scale: OutlineScale) -> Result<GlyphScaler, FontError> {
        let scaler = match scale {
            OutlineScale::FontUnits => ScalerFont::unhinted(self.font.clone(), None),
            OutlineScale::Pixels(ppem) if valid_ppem(ppem) => {
                ScalerFont::unhinted(self.font.clone(), Some(ppem))
            }
            OutlineScale::HintedPixels(ppem) if valid_ppem(ppem) => {
                ScalerFont::hinted(self.font.clone(), ppem, HintOptions::interpreter())
            }
            OutlineScale::Pixels(_) | OutlineScale::HintedPixels(_) => {
                return Err(FontError::InvalidPixelsPerEm);
            }
        };
        Ok(GlyphScaler(scaler))
    }
}

/// Shapes a caller-delimited grapheme or shaping cluster with the first
/// candidate that covers its glyphs and requested variation selectors.
///
/// The caller supplies the candidate order, typically led by a bundled or
/// user-selected face. Ligatures may form within the cluster. A missing
/// cluster returns `None`. A covered cluster can contain multiple glyphs,
/// and coverage applies to monochrome and color glyphs alike.
pub fn shape_cluster(
    faces: &[FontFace],
    text: &str,
    direction: RunDirection,
) -> Result<Option<ShapedCluster>, FontError> {
    if faces.len() > MAX_FALLBACK_FACES {
        return Err(FontError::TooManyFallbackFaces(faces.len()));
    }
    if text.is_empty() {
        return Ok(None);
    }
    for (candidate_index, face) in faces.iter().enumerate() {
        let glyphs = face.shape_text(text, direction, &[], true)?;
        if glyphs.iter().all(|glyph| glyph.id != GlyphId::NOTDEF) {
            return Ok(Some(ShapedCluster {
                candidate_index,
                glyphs,
            }));
        }
    }
    Ok(None)
}

fn valid_ppem(ppem: f32) -> bool {
    ppem.is_finite() && ppem > 0.0
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RunDirection {
    #[default]
    Auto,
    LeftToRight,
    RightToLeft,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShapedGlyph {
    pub id: GlyphId,
    pub cluster: u32,
    /// Horizontal and vertical advance in font units, with positive y upward.
    pub advance: [i32; 2],
    /// Horizontal and vertical origin offset in font units.
    pub offset: [i32; 2],
}

#[derive(Debug, Eq, PartialEq)]
pub struct ShapedCluster {
    /// Position in the caller's candidate slice.
    pub candidate_index: usize,
    pub glyphs: Vec<ShapedGlyph>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OutlineScale {
    FontUnits,
    /// Scaled outlines. TrueType fonts that require hinting retain their hints.
    Pixels(f32),
    /// Scaled outlines with the hints provided by the font.
    HintedPixels(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
}

pub struct GlyphScaler(ScalerFont);

impl GlyphScaler {
    pub fn has_outline(&self, glyph: GlyphId) -> bool {
        self.0.outline(glyph).is_some()
    }

    /// Horizontal line metrics in the scaler's units. The descent is
    /// typically negative in the font's y-up coordinate system.
    pub fn line_metrics(&self) -> Option<LineMetrics> {
        self.0.metrics().h_line().map(|line| LineMetrics {
            ascent: line.ascender,
            descent: line.descender,
            line_gap: line.line_gap,
        })
    }

    /// Returns the glyph's linear advance, including for glyphs with no outline.
    pub fn horizontal_advance(&self, glyph: GlyphId) -> Result<f32, FontError> {
        self.check_glyph(glyph)?;
        Ok(self.0.linear_glyph_metrics().h_advance(glyph))
    }

    /// Returns the closed vector contours of a glyph in the scaler's units.
    ///
    /// `None` indicates no outline source. An empty outline represents an
    /// outline glyph without visible geometry, such as a space.
    pub fn outline(&self, glyph: GlyphId) -> Result<Option<GlyphOutline>, FontError> {
        self.check_glyph(glyph)?;
        let Some(outline) = self.0.outline(glyph) else {
            return Ok(None);
        };
        let mut builder = outline::OutlineBuilder::default();
        let metrics = outline
            .draw(DrawMemory::Scratch, &mut builder)
            .map_err(FontError::Scale)?;
        builder.finish(metrics).map(Some)
    }

    fn check_glyph(&self, glyph: GlyphId) -> Result<(), FontError> {
        if glyph.to_u32() >= self.0.font().num_glyphs() {
            return Err(FontError::InvalidGlyph(glyph));
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum FontError {
    InvalidFace(u32),
    InvalidVariationValue,
    RunTooLong(usize),
    TooManyFallbackFaces(usize),
    Shape(harfrust::ShapeError),
    ShapeBudget,
    InvalidPixelsPerEm,
    InvalidGlyph(GlyphId),
    Scale(skrifa::ScaleError),
    OutlineBudget,
    InvalidOutline,
}

impl fmt::Display for FontError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFace(index) => write!(f, "missing or invalid font face {index}"),
            Self::InvalidVariationValue => f.write_str("variation values must be finite"),
            Self::RunTooLong(bytes) => {
                write!(f, "shaping run uses {bytes} bytes (limit {MAX_RUN_BYTES})")
            }
            Self::TooManyFallbackFaces(count) => {
                write!(
                    f,
                    "cluster has {count} font candidates (limit {MAX_FALLBACK_FACES})"
                )
            }
            Self::Shape(error) => write!(f, "cannot shape text: {error}"),
            Self::ShapeBudget => f.write_str("shaper exhausted its operation or allocation budget"),
            Self::InvalidPixelsPerEm => f.write_str("pixels per em must be finite and positive"),
            Self::InvalidGlyph(glyph) => write!(f, "glyph {glyph} is outside the font face"),
            Self::Scale(error) => write!(f, "cannot draw glyph outline: {error}"),
            Self::OutlineBudget => f.write_str("glyph outline exceeds its edge budget"),
            Self::InvalidOutline => f.write_str("glyph outline has invalid geometry"),
        }
    }
}

impl std::error::Error for FontError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Shape(error) => Some(error),
            Self::Scale(error) => Some(error),
            _ => None,
        }
    }
}
