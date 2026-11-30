use ruserbox_fonts::{Edge, FontFace, GlyphId, OutlineScale, RunDirection, Tag};

const CANTARELL: &[u8] = include_bytes!("fixtures/cantarell_vf_trimmed.ttf");

#[test]
fn one_variation_location_controls_shaping_and_cubic_outlines() {
    let default = FontFace::new(CANTARELL, 0).unwrap();
    assert!(default.normalized_coords().is_empty());
    let axis = default.variation_axes().next().unwrap();
    assert_eq!(axis.tag(), Tag::new(b"wght"));
    assert_eq!(axis.default_value(), 400.0);

    let light = default
        .with_variations(&[(axis.tag(), axis.min_value())])
        .unwrap();
    let heavy = default
        .with_variations(&[(axis.tag(), axis.max_value())])
        .unwrap();
    assert_eq!(light.normalized_coords()[0].to_f32(), -1.0);
    assert_eq!(heavy.normalized_coords()[0].to_f32(), 1.0);

    let shape_and_outline = |face: &FontFace| {
        let glyph = face.shape("j", RunDirection::Auto).unwrap()[0];
        assert_ne!(glyph.id, GlyphId::NOTDEF);
        let scaler = face.scaler(OutlineScale::FontUnits).unwrap();
        assert_eq!(
            scaler.horizontal_advance(glyph.id).unwrap(),
            glyph.advance[0] as f32
        );
        (glyph, scaler.outline(glyph.id).unwrap().unwrap())
    };
    let (light_glyph, light_outline) = shape_and_outline(&light);
    let (heavy_glyph, heavy_outline) = shape_and_outline(&heavy);
    assert_eq!(light_glyph.id, heavy_glyph.id);
    assert_eq!(light_glyph.advance[0], 235);
    assert_eq!(heavy_glyph.advance[0], 297);
    assert!(
        light_outline
            .edges()
            .iter()
            .any(|edge| matches!(edge, Edge::Cubic(_)))
    );
    assert_ne!(light_outline.edges(), heavy_outline.edges());
}
