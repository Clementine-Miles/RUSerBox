use crate::parser::Parameter;

/// A color reference resolved against the active terminal palette by the renderer.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Color {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Underline {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Rendition {
    pub foreground: Color,
    pub background: Color,
    pub underline_color: Color,
    pub underline: Underline,
    pub bold: bool,
    pub faint: bool,
    pub italic: bool,
    pub blink: bool,
    pub inverse: bool,
    pub hidden: bool,
    pub strikethrough: bool,
}

impl Rendition {
    pub(crate) fn apply(&mut self, parameters: &[Parameter]) {
        if parameters.is_empty() {
            *self = Self::default();
        }

        let mut parameters = parameters.iter();
        while let Some(parameter) = parameters.next() {
            let value = parameter.value.unwrap_or(0);
            match value {
                0 => *self = Self::default(),
                1 => self.bold = true,
                2 => self.faint = true,
                3 => self.italic = true,
                4 => {
                    self.underline = match parameter.subparameters() {
                        [] | [Some(1)] => Underline::Single,
                        [Some(2)] => Underline::Double,
                        [Some(3)] => Underline::Curly,
                        [Some(4)] => Underline::Dotted,
                        [Some(5)] => Underline::Dashed,
                        _ => Underline::None,
                    }
                }
                5 => self.blink = true,
                7 => self.inverse = true,
                8 => self.hidden = true,
                9 => self.strikethrough = true,
                21 => self.underline = Underline::Double,
                22 => {
                    self.bold = false;
                    self.faint = false;
                }
                23 => self.italic = false,
                24 => self.underline = Underline::None,
                25 => self.blink = false,
                27 => self.inverse = false,
                28 => self.hidden = false,
                29 => self.strikethrough = false,
                30..=37 => self.foreground = Color::Indexed((value - 30) as u8),
                38 | 48 | 58 => {
                    if let Some(color) = extended_color(parameter, &mut parameters) {
                        match value {
                            38 => self.foreground = color,
                            48 => self.background = color,
                            _ => self.underline_color = color,
                        }
                    }
                }
                39 => self.foreground = Color::Default,
                40..=47 => self.background = Color::Indexed((value - 40) as u8),
                49 => self.background = Color::Default,
                59 => self.underline_color = Color::Default,
                90..=97 => self.foreground = Color::Indexed((value - 90 + 8) as u8),
                100..=107 => self.background = Color::Indexed((value - 100 + 8) as u8),
                _ => {}
            }
        }
    }
}

fn extended_color<'a>(
    parameter: &Parameter,
    parameters: &mut impl Iterator<Item = &'a Parameter>,
) -> Option<Color> {
    let octet = |value: Option<u32>| value.and_then(|value| u8::try_from(value).ok());
    let rgb = |red, green, blue| Some(Color::Rgb(octet(red)?, octet(green)?, octet(blue)?));
    let indexed = |value| octet(value).map(Color::Indexed);

    match parameter.subparameters() {
        [Some(5), index] => indexed(*index),
        [Some(2), red, green, blue] | [Some(2), _, red, green, blue, ..] => {
            rgb(*red, *green, *blue)
        }
        [] => {
            let mut next_value = || parameters.next().and_then(|parameter| parameter.value);
            match next_value() {
                Some(5) => indexed(next_value()),
                Some(2) => rgb(next_value(), next_value(), next_value()),
                _ => None,
            }
        }
        _ => None,
    }
}
