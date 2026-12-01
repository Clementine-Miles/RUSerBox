// Generated from the ServerBox_Gruvbox_Theme palette at
// d5089d64e7341d76fc538e57590d1b1adcea8ab4, via the roles preserved in
// 3b589fb3:lib/data/res/gruvbox_palettes.g.dart. See THIRD_PARTY_NOTICES.md.

use super::{Accent, Brightness, Contrast, Family, Surfaces, rgb};

pub(super) fn surfaces(
    family: Family,
    contrast: Contrast,
    accent: Accent,
    brightness: Brightness,
) -> Surfaces {
    use {Accent::*, Brightness::*, Contrast::*, Family::*};
    match (family, contrast, brightness) {
        (Gruvbox, _, Light) => Surfaces {
            canvas: rgb(0xfb_f1_c7),
            panel: rgb(0xeb_db_b2),
            elevated: rgb(0xe0_d0_aa),
            border: rgb(0x5d_54_4a),
            foreground: rgb(0x3c_38_36),
            muted: rgb(0x50_49_45),
            accent: match accent {
                Green => rgb(0x50_4d_09),
                Blue => rgb(0x06_51_5f),
            },
            on_accent: rgb(0xfb_f1_c7),
            selection: match accent {
                Green => rgb(0xe5_dc_a8),
                Blue => rgb(0xd2_d9_ba),
            },
        },
        (Gruvbox, _, Dark) => Surfaces {
            canvas: rgb(0x28_28_28),
            panel: rgb(0x3c_38_36),
            elevated: rgb(0x46_40_3e),
            border: rgb(0xba_b1_a7),
            foreground: rgb(0xeb_db_b2),
            muted: rgb(0xd5_c4_a1),
            accent: match accent {
                Green => rgb(0xdc_dd_92),
                Blue => rgb(0xcd_db_d6),
            },
            on_accent: rgb(0x14_16_17),
            selection: match accent {
                Green => rgb(0x45_45_28),
                Blue => rgb(0x3a_41_3e),
            },
        },
        (Material, Hard, Light) => Surfaces {
            canvas: rgb(0xf9_f5_d7),
            panel: rgb(0xf3_ea_c7),
            elevated: rgb(0xf2_e5_bc),
            border: rgb(0x6b_60_55),
            foreground: rgb(0x65_47_35),
            muted: rgb(0x4f_38_29),
            accent: match accent {
                Green => rgb(0x45_4d_1d),
                Blue => rgb(0x30_4d_54),
            },
            on_accent: rgb(0xfb_f1_c7),
            selection: match accent {
                Green => rgb(0xdd_e5_c2),
                Blue => rgb(0xd9_e1_cc),
            },
        },
        (Material, Hard, Dark) => Surfaces {
            canvas: rgb(0x1d_20_21),
            panel: rgb(0x32_30_2f),
            elevated: rgb(0x3c_38_36),
            border: rgb(0xb1_a6_9b),
            foreground: rgb(0xd4_be_98),
            muted: rgb(0xdd_c7_a1),
            accent: match accent {
                Green => rgb(0xdd_e3_c3),
                Blue => rgb(0xd2_e3_df),
            },
            on_accent: rgb(0x14_16_17),
            selection: match accent {
                Green => rgb(0x33_3e_34),
                Blue => rgb(0x2e_3b_3b),
            },
        },
        (Material, Medium, Light) => Surfaces {
            canvas: rgb(0xfb_f1_c7),
            panel: rgb(0xf2_e5_bc),
            elevated: rgb(0xee_e0_b7),
            border: rgb(0x68_5d_52),
            foreground: rgb(0x65_47_35),
            muted: rgb(0x4f_38_29),
            accent: match accent {
                Green => rgb(0x45_4d_1d),
                Blue => rgb(0x30_4d_54),
            },
            on_accent: rgb(0xfb_f1_c7),
            selection: match accent {
                Green => rgb(0xde_e2_b6),
                Blue => rgb(0xda_de_c0),
            },
        },
        (Material, Medium, Dark) => Surfaces {
            canvas: rgb(0x28_28_28),
            panel: rgb(0x3a_37_35),
            elevated: rgb(0x45_40_3d),
            border: rgb(0xba_b1_a7),
            foreground: rgb(0xd4_be_98),
            muted: rgb(0xdd_c7_a1),
            accent: match accent {
                Green => rgb(0xdd_e3_c3),
                Blue => rgb(0xd2_e3_df),
            },
            on_accent: rgb(0x14_16_17),
            selection: match accent {
                Green => rgb(0x3b_44_39),
                Blue => rgb(0x37_41_41),
            },
        },
        (Material, Soft, Light) => Surfaces {
            canvas: rgb(0xf2_e5_bc),
            panel: rgb(0xeb_db_b2),
            elevated: rgb(0xe6_d5_ae),
            border: rgb(0x60_56_4d),
            foreground: rgb(0x65_47_35),
            muted: rgb(0x4f_38_29),
            accent: match accent {
                Green => rgb(0x45_4d_1d),
                Blue => rgb(0x30_4d_54),
            },
            on_accent: rgb(0xfb_f1_c7),
            selection: match accent {
                Green => rgb(0xd7_d9_ae),
                Blue => rgb(0xd3_d5_b8),
            },
        },
        (Material, Soft, Dark) => Surfaces {
            canvas: rgb(0x32_30_2f),
            panel: rgb(0x46_41_3e),
            elevated: rgb(0x50_49_45),
            border: rgb(0xc6_bf_b7),
            foreground: rgb(0xd4_be_98),
            muted: rgb(0xdd_c7_a1),
            accent: match accent {
                Green => rgb(0xdd_e3_c3),
                Blue => rgb(0xd2_e3_df),
            },
            on_accent: rgb(0x14_16_17),
            selection: match accent {
                Green => rgb(0x42_4a_3e),
                Blue => rgb(0x40_49_46),
            },
        },
    }
}
