use ruserbox_fonts::{
    FontError, FontFace, GlyphId, MAX_FALLBACK_FACES, MAX_RUN_BYTES, OutlineScale, RunDirection,
    Tag, shape_cluster,
};

const HACK: &[u8] = include_bytes!("../../../assets/fonts/HackNerdFontMono-Regular.ttf");
const JETBRAINS: &[u8] =
    include_bytes!("../../../assets/fonts/JetBrainsMonoNLNerdFontMono-Regular.ttf");

#[test]
fn bundled_fonts_preserve_grapheme_clusters_and_nerd_font_glyphs() {
    let text = "e\u{0301}\u{e0b0}->";
    for data in [HACK, JETBRAINS] {
        let face = FontFace::new(data, 0).unwrap();
        let glyphs = face.shape(text, RunDirection::LeftToRight).unwrap();
        let clusters = glyphs.iter().map(|glyph| glyph.cluster).collect::<Vec<_>>();
        assert_eq!(clusters, [0, 3, 6, 7]);
        assert!(glyphs.iter().all(|glyph| glyph.id != GlyphId::NOTDEF));
        assert!(glyphs.iter().all(|glyph| glyph.advance[0] > 0));
        assert!(glyphs.iter().all(|glyph| glyph.advance[1] == 0));

        let missing = face.shape("\u{10ffff}", RunDirection::Auto).unwrap();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].id, GlyphId::NOTDEF);
    }
}

#[test]
fn right_to_left_clusters_remain_utf8_offsets() {
    let face = FontFace::new(HACK, 0).unwrap();
    let glyphs = face.shape("öéñ", RunDirection::RightToLeft).unwrap();
    let clusters = glyphs.iter().map(|glyph| glyph.cluster).collect::<Vec<_>>();
    assert_eq!(clusters, [4, 2, 0]);
    assert!(glyphs.iter().all(|glyph| glyph.id != GlyphId::NOTDEF));
}

#[test]
fn fallback_shapes_the_whole_cluster_and_checks_variation_selectors() {
    let primary = FontFace::new(HACK, 0).unwrap();
    let fallback = FontFace::new(JETBRAINS, 0).unwrap();
    let faces = [primary, fallback];
    assert_eq!(
        shape_cluster(&faces, "g", RunDirection::Auto)
            .unwrap()
            .unwrap()
            .candidate_index,
        0
    );

    // Hack covers the base character. JetBrains supplies the whole cluster
    // because Hack lacks the combining mark.
    let selected = shape_cluster(&faces, "g\u{0308}", RunDirection::Auto)
        .unwrap()
        .unwrap();
    assert_eq!(selected.candidate_index, 1);
    assert_eq!(selected.glyphs.len(), 2);
    assert!(
        selected
            .glyphs
            .iter()
            .all(|glyph| glyph.cluster == 0 && glyph.id != GlyphId::NOTDEF)
    );
    assert!(
        shape_cluster(&faces, "中", RunDirection::Auto)
            .unwrap()
            .is_none()
    );

    assert!(
        shape_cluster(&faces, "♥", RunDirection::Auto)
            .unwrap()
            .is_some()
    );
    assert!(
        shape_cluster(&faces, "♥\u{fe0f}", RunDirection::Auto)
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        shape_cluster(
            &vec![faces[0].clone(); MAX_FALLBACK_FACES + 1],
            "g",
            RunDirection::Auto
        ),
        Err(FontError::TooManyFallbackFaces(_))
    ));
}

#[test]
fn outline_scaling_preserves_closed_contours_and_holes() {
    let face = FontFace::new(HACK, 0).unwrap();
    let shaped = face.shape("O ", RunDirection::Auto).unwrap();
    let o = shaped[0];
    let space = shaped[1];

    let design = face.scaler(OutlineScale::FontUnits).unwrap();
    assert_eq!(
        design.horizontal_advance(o.id).unwrap(),
        o.advance[0] as f32
    );
    assert!(design.horizontal_advance(space.id).unwrap() > 0.0);
    assert!(
        design
            .outline(space.id)
            .unwrap()
            .is_none_or(|outline| outline.edges().is_empty())
    );

    let ppem = 16.0;
    let pixels = face.scaler(OutlineScale::Pixels(ppem)).unwrap();
    let line = pixels.line_metrics().unwrap();
    assert!(line.ascent > 0.0 && line.descent < 0.0);
    let outline = pixels.outline(o.id).unwrap().unwrap();
    let areas = outline
        .contours()
        .map(|contour| {
            let mut area = 0.0;
            let mut previous = *contour.last().unwrap().points().last().unwrap();
            for edge in contour {
                let points = edge.points();
                let start = points[0];
                let end = *points.last().unwrap();
                assert_eq!(previous, start);
                assert!(
                    points
                        .iter()
                        .all(|point| point.x.is_finite() && point.y.is_finite())
                );
                area += start.x * end.y - end.x * start.y;
                previous = end;
            }
            area
        })
        .collect::<Vec<_>>();
    assert_eq!(areas.len(), 2);
    assert!(areas[0] * areas[1] < 0.0);

    let scale = ppem / f32::from(face.units_per_em());
    let design_outline = design.outline(o.id).unwrap().unwrap();
    assert_eq!(outline.edges().len(), design_outline.edges().len());
    for (pixel_edge, design_edge) in outline.edges().iter().zip(design_outline.edges()) {
        for (pixel, design) in pixel_edge.points().iter().zip(design_edge.points()) {
            // Unhinted TrueType coordinates at a size are quantized to 26.6.
            assert!((pixel.x - design.x * scale).abs() <= 1.0 / 64.0);
            assert!((pixel.y - design.y * scale).abs() <= 1.0 / 64.0);
        }
    }

    let hinted = face.scaler(OutlineScale::HintedPixels(ppem)).unwrap();
    assert!(!hinted.outline(o.id).unwrap().unwrap().edges().is_empty());
}

#[test]
fn invalid_inputs_report_errors_without_returning_partial_results() {
    assert!(matches!(
        FontFace::new(b"invalid".as_slice(), 0),
        Err(FontError::InvalidFace(0))
    ));
    assert!(matches!(
        FontFace::new(HACK, 1),
        Err(FontError::InvalidFace(1))
    ));
    let face = FontFace::new(HACK, 0).unwrap();
    assert!(face.shape("", RunDirection::Auto).unwrap().is_empty());
    assert!(matches!(
        face.shape(&"a".repeat(MAX_RUN_BYTES + 1), RunDirection::Auto),
        Err(FontError::RunTooLong(_))
    ));
    assert!(matches!(
        face.with_variations(&[(Tag::new(b"wght"), f32::NAN)]),
        Err(FontError::InvalidVariationValue)
    ));
    assert!(matches!(
        face.scaler(OutlineScale::Pixels(0.0)),
        Err(FontError::InvalidPixelsPerEm)
    ));
    assert!(matches!(
        face.scaler(OutlineScale::FontUnits)
            .unwrap()
            .outline(GlyphId::new(u32::MAX)),
        Err(FontError::InvalidGlyph(_))
    ));
}

#[test]
fn collection_indices_select_distinct_faces() {
    // TTC v1 header followed by the existing sfnt fonts. Table directory
    // offsets in a collection are relative to its common file start.
    let mut collection = b"ttcf\0\x01\0\0\0\0\0\x02".to_vec();
    collection.resize(20, 0);
    for (index, data) in [HACK, JETBRAINS].into_iter().enumerate() {
        let offset = collection.len();
        let header_offset = 12 + 4 * index;
        collection[header_offset..header_offset + 4]
            .copy_from_slice(&(offset as u32).to_be_bytes());
        collection.extend_from_slice(data);
        let table_count = u16::from_be_bytes(data[4..6].try_into().unwrap()) as usize;
        for table in 0..table_count {
            let record = 12 + table * 16 + 8;
            let table_offset = u32::from_be_bytes(data[record..record + 4].try_into().unwrap());
            collection[offset + record..offset + record + 4]
                .copy_from_slice(&(offset as u32 + table_offset).to_be_bytes());
        }
        collection.resize(collection.len().next_multiple_of(4), 0);
    }

    let collection: ruserbox_fonts::FontData = collection.into();
    for (index, data) in [HACK, JETBRAINS].into_iter().enumerate() {
        let face = FontFace::new(collection.clone(), index as u32).unwrap();
        let original = FontFace::new(data, 0).unwrap();
        assert_eq!(face.face_index(), index as u32);
        assert_eq!(face.units_per_em(), original.units_per_em());
        assert_eq!(
            face.shape("R\u{e0b0}", RunDirection::Auto).unwrap(),
            original.shape("R\u{e0b0}", RunDirection::Auto).unwrap()
        );
    }
    assert!(matches!(
        FontFace::new(collection, 2),
        Err(FontError::InvalidFace(2))
    ));
}
