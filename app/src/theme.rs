//! Gruvbox display colors shared by application chrome and terminal rendering.

use ruserbox_terminal::Color;

mod palettes;

pub type Rgb = [u8; 3];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Brightness {
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    System,
    Light,
    Dark,
}

impl Mode {
    pub fn resolve(self, system: Brightness) -> Brightness {
        match self {
            Self::System => system,
            Self::Light => Brightness::Light,
            Self::Dark => Brightness::Dark,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Family {
    Gruvbox,
    #[default]
    Material,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Contrast {
    Hard,
    #[default]
    Medium,
    Soft,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Accent {
    Green,
    #[default]
    Blue,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Theme {
    pub mode: Mode,
    pub family: Family,
    pub contrast: Contrast,
    pub accent: Accent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Surfaces {
    pub canvas: Rgb,
    pub panel: Rgb,
    pub elevated: Rgb,
    pub border: Rgb,
    pub foreground: Rgb,
    pub muted: Rgb,
    pub accent: Rgb,
    pub on_accent: Rgb,
    pub selection: Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusColors {
    pub success: Rgb,
    pub warning: Rgb,
    pub error: Rgb,
    pub info: Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChartColors {
    pub cpu: Rgb,
    pub memory: Rgb,
    pub disk_read: Rgb,
    pub disk_write: Rgb,
    pub download: Rgb,
    pub upload: Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub brightness: Brightness,
    pub surfaces: Surfaces,
    pub status: StatusColors,
    pub charts: ChartColors,
    pub ansi: [Rgb; 16],
}

impl Theme {
    pub fn resolve(self, system: Brightness) -> Palette {
        let brightness = self.mode.resolve(system);
        let surfaces = palettes::surfaces(self.family, self.contrast, self.accent, brightness);
        // Canonical anchors in upstream order.
        let [red, orange, yellow, green, aqua, blue, purple] = match (self.family, brightness) {
            (Family::Gruvbox, Brightness::Dark) => [
                0xfb_49_34, 0xfe_80_19, 0xfa_bd_2f, 0xb8_bb_26, 0x8e_c0_7c, 0x83_a5_98, 0xd3_86_9b,
            ],
            (Family::Gruvbox, Brightness::Light) => [
                0x9d_00_06, 0xaf_3a_03, 0xb5_76_14, 0x79_74_0e, 0x42_7b_58, 0x07_66_78, 0x8f_3f_71,
            ],
            (Family::Material, Brightness::Dark) => [
                0xea_69_62, 0xe7_8a_4e, 0xd8_a6_57, 0xa9_b6_65, 0x89_b4_82, 0x7d_ae_a3, 0xd3_86_9b,
            ],
            (Family::Material, Brightness::Light) => [
                0xc1_4a_4a, 0xc3_5e_0a, 0xb4_71_09, 0x6c_78_2e, 0x4c_7a_5d, 0x45_70_7a, 0x94_5e_80,
            ],
        }
        .map(rgb);
        let (cpu, download) = match self.accent {
            Accent::Green => (green, blue),
            Accent::Blue => (blue, green),
        };
        let bright = [red, green, yellow, blue, purple, aqua];
        let normal = match self.family {
            Family::Gruvbox => [
                0xcc_24_1d, 0x98_97_1a, 0xd7_99_21, 0x45_85_88, 0xb1_62_86, 0x68_9d_6a,
            ]
            .map(rgb),
            Family::Material => bright,
        };
        let [black, white, bright_white] = match brightness {
            Brightness::Dark => [0x28_28_28, 0xa8_99_84, 0xeb_db_b2],
            Brightness::Light => [0xfb_f1_c7, 0x7c6f64, 0x3c_38_36],
        }
        .map(rgb);
        let mut ansi = [black; 16];
        ansi[1..7].copy_from_slice(&normal);
        ansi[7] = white;
        ansi[8] = rgb(0x92_83_74);
        ansi[9..15].copy_from_slice(&bright);
        ansi[15] = bright_white;
        Palette {
            brightness,
            surfaces,
            status: StatusColors {
                success: green,
                warning: yellow,
                error: red,
                info: blue,
            },
            charts: ChartColors {
                cpu,
                memory: purple,
                disk_read: aqua,
                disk_write: yellow,
                download,
                upload: orange,
            },
            ansi,
        }
    }
}

impl Palette {
    pub fn terminal_colors(&self, foreground: Color, background: Color) -> (Rgb, Rgb) {
        (
            self.terminal_color(foreground, self.surfaces.foreground),
            self.terminal_color(background, self.surfaces.canvas),
        )
    }

    fn terminal_color(&self, color: Color, default: Rgb) -> Rgb {
        match color {
            Color::Default => default,
            Color::Rgb(red, green, blue) => [red, green, blue],
            Color::Indexed(index @ 0..=15) => self.ansi[usize::from(index)],
            Color::Indexed(index @ 16..=231) => {
                let index = index - 16;
                const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
                [index / 36, index / 6 % 6, index % 6].map(|level| LEVELS[usize::from(level)])
            }
            Color::Indexed(index) => [8 + 10 * (index - 232); 3],
        }
    }
}

const fn rgb(hex: u32) -> Rgb {
    let [_, r, g, b] = hex.to_be_bytes();
    [r, g, b]
}

#[cfg(test)]
mod tests;
