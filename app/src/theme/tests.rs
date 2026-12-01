use super::*;

#[test]
fn legacy_variants_and_system_mode_select_expected_surfaces() {
    for (family, contrast, expected_light, expected_dark) in [
        (Family::Gruvbox, Contrast::Medium, 0xfb_f1_c7, 0x28_28_28),
        (Family::Gruvbox, Contrast::Hard, 0xfb_f1_c7, 0x28_28_28),
        (Family::Gruvbox, Contrast::Soft, 0xfb_f1_c7, 0x28_28_28),
        (Family::Material, Contrast::Medium, 0xfb_f1_c7, 0x28_28_28),
        (Family::Material, Contrast::Hard, 0xf9_f5_d7, 0x1d_20_21),
        (Family::Material, Contrast::Soft, 0xf2_e5_bc, 0x32_30_2f),
    ] {
        for accent in [Accent::Green, Accent::Blue] {
            let theme = Theme {
                family,
                contrast,
                accent,
                ..Theme::default()
            };
            assert_eq!(
                theme.resolve(Brightness::Dark).surfaces.canvas,
                rgb(expected_dark)
            );
            let light = theme.resolve(Brightness::Light);
            assert_eq!(light.surfaces.canvas, rgb(expected_light));
            assert_eq!(
                Theme {
                    mode: Mode::Light,
                    ..theme
                }
                .resolve(Brightness::Dark),
                light
            );
            assert_eq!(
                Theme {
                    mode: Mode::Dark,
                    ..theme
                }
                .resolve(Brightness::Light),
                theme.resolve(Brightness::Dark)
            );
        }
    }
}

#[test]
fn chart_accent_uses_the_canonical_anchor() {
    let blue = Theme::default().resolve(Brightness::Dark);
    let green = Theme {
        accent: Accent::Green,
        ..Theme::default()
    }
    .resolve(Brightness::Dark);
    assert_eq!(blue.charts.cpu, rgb(0x7d_ae_a3));
    assert_eq!(blue.charts.cpu, green.charts.download);
    assert_eq!(green.charts.cpu, blue.charts.download);
    assert_eq!(blue.ansi, green.ansi);
    assert_eq!(blue.surfaces.accent, rgb(0xd2_e3_df));
    assert_eq!(green.surfaces.accent, rgb(0xdd_e3_c3));
}

#[test]
fn terminal_preserves_true_color_and_the_extended_ansi_range() {
    let classic = Theme {
        family: Family::Gruvbox,
        ..Theme::default()
    }
    .resolve(Brightness::Dark);
    assert_eq!(classic.ansi[1], rgb(0xcc_24_1d));
    assert_eq!(classic.ansi[9], rgb(0xfb_49_34));
    assert_eq!(
        classic.terminal_colors(Color::Default, Color::Default),
        (rgb(0xeb_db_b2), rgb(0x28_28_28))
    );
    assert_eq!(
        classic.terminal_colors(Color::Indexed(16), Color::Indexed(231)),
        ([0; 3], [255; 3])
    );
    assert_eq!(
        classic.terminal_colors(Color::Indexed(232), Color::Indexed(255)),
        ([8; 3], [238; 3])
    );
    assert_eq!(
        classic.terminal_colors(Color::Rgb(1, 2, 3), Color::Indexed(67)),
        ([1, 2, 3], [95, 135, 175])
    );
}
