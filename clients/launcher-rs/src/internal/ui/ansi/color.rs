//! Terminal colours and their nearest match in smaller palettes.

/// A colour as the escape sequences name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    Basic(u8),
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl Color {
    /// Reads `#rrggbb`, `#rgb` or a palette number.
    pub fn parse(text: &str) -> Option<Color> {
        if let Some(hex) = text.strip_prefix('#') {
            return parse_hex(hex);
        }
        let number = text.parse::<i64>().ok()?.unsigned_abs();
        match number {
            0..16 => Some(Color::Basic(number as u8)),
            16..256 => Some(Color::Indexed(number as u8)),
            _ => Some(Color::Rgb(
                (number >> 16) as u8,
                (number >> 8) as u8,
                number as u8,
            )),
        }
    }

    pub fn from_cmyk(cyan: u8, magenta: u8, yellow: u8, black: u8) -> Color {
        let white = 0xffff - u32::from(black) * 0x101;
        let channel = |ink: u8| (((0xffff - u32::from(ink) * 0x101) * white / 0xffff) >> 8) as u8;
        Color::Rgb(channel(cyan), channel(magenta), channel(yellow))
    }

    pub fn foreground_code(self) -> String {
        match self {
            Color::Basic(index @ 0..8) => (30 + index).to_string(),
            Color::Basic(index) => (82 + index).to_string(),
            _ => self.extended_code(38),
        }
    }

    pub fn background_code(self) -> String {
        match self {
            Color::Basic(index @ 0..8) => (40 + index).to_string(),
            Color::Basic(index) => (92 + index).to_string(),
            _ => self.extended_code(48),
        }
    }

    pub fn underline_code(self) -> String {
        self.extended_code(58)
    }

    fn extended_code(self, target: u8) -> String {
        match self {
            Color::Basic(index) | Color::Indexed(index) => format!("{target};5;{index}"),
            Color::Rgb(r, g, b) => format!("{target};2;{r};{g};{b}"),
        }
    }

    /// The nearest of the 256 palette colours.
    pub fn to_256(self) -> Color {
        match self {
            Color::Rgb(r, g, b) => Color::Indexed(nearest_256([r, g, b])),
            palette => palette,
        }
    }

    /// The nearest of the 16 basic colours.
    pub fn to_16(self) -> Color {
        match self.to_256() {
            Color::Indexed(index) => Color::Basic(INDEXED_TO_BASIC[usize::from(index)]),
            basic => basic,
        }
    }
}

fn parse_hex(hex: &str) -> Option<Color> {
    let digits: Vec<u8> = hex
        .chars()
        .map(|c| c.to_digit(16).map(|digit| digit as u8))
        .collect::<Option<_>>()?;
    match digits[..] {
        [a, b, c, d, e, f] => Some(Color::Rgb(a << 4 | b, c << 4 | d, e << 4 | f)),
        [r, g, b] => Some(Color::Rgb(r * 17, g * 17, b * 17)),
        _ => None,
    }
}

const CUBE_LEVELS: [u8; 6] = [0x00, 0x5f, 0x87, 0xaf, 0xd7, 0xff];

fn cube_index(value: u8) -> usize {
    match value {
        0..48 => 0,
        48..115 => 1,
        _ => usize::from((value - 35) / 40),
    }
}

/// Chooses between the 6x6x6 cube and the grey ramp by perceived distance.
fn nearest_256(rgb: [u8; 3]) -> u8 {
    let indexes = rgb.map(cube_index);
    let cube = indexes.map(|index| CUBE_LEVELS[index]);
    let cube_color = (16 + 36 * indexes[0] + 6 * indexes[1] + indexes[2]) as u8;
    if cube == rgb {
        return cube_color;
    }
    let average = rgb.iter().map(|&c| i32::from(c)).sum::<i32>() / 3;
    let grey_index = if average > 238 {
        23
    } else {
        (average - 3) / 10
    };
    let grey = (8 + 10 * grey_index) as u8;
    let color = hsluv(rgb);
    if distance(color, hsluv(cube)) <= distance(color, hsluv([grey; 3])) {
        cube_color
    } else {
        (232 + grey_index) as u8
    }
}

fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    let hue = (a[0] - b[0]) / 100.0;
    let saturation = a[1] - b[1];
    let lightness = a[2] - b[2];
    (hue * hue + saturation * saturation + lightness * lightness).sqrt()
}

const WHITE: [f64; 3] = [0.95045592705167, 1.0, 1.089057750759878];

fn linearize(value: u8) -> f64 {
    let v = f64::from(value) / 255.0;
    if v <= 0.04045 {
        return v / 12.92;
    }
    ((v + 0.055) / 1.055).powf(2.4)
}

fn chromaticity([x, y, z]: [f64; 3]) -> (f64, f64) {
    let denominator = x + 15.0 * y + 3.0 * z;
    if denominator == 0.0 {
        return (0.0, 0.0);
    }
    (4.0 * x / denominator, 9.0 * y / denominator)
}

/// Lightness, u and v of the CIELUV space.
#[allow(clippy::excessive_precision)]
fn luv(rgb: [u8; 3]) -> [f64; 3] {
    let [r, g, b] = rgb.map(linearize);
    let xyz = [
        0.41239079926595948 * r + 0.35758433938387796 * g + 0.18048078840183429 * b,
        0.21263900587151036 * r + 0.71516867876775593 * g + 0.072192315360733715 * b,
        0.019330818715591851 * r + 0.11919477979462599 * g + 0.95053215224966058 * b,
    ];
    let y = xyz[1] / WHITE[1];
    let lightness = if y <= 6.0 / 29.0 * 6.0 / 29.0 * 6.0 / 29.0 {
        y * (29.0 / 3.0 * 29.0 / 3.0 * 29.0 / 3.0) / 100.0
    } else {
        1.16 * y.cbrt() - 0.16
    };
    let (u, v) = chromaticity(xyz);
    let (white_u, white_v) = chromaticity(WHITE);
    [
        lightness,
        13.0 * lightness * (u - white_u),
        13.0 * lightness * (v - white_v),
    ]
}

/// Hue in degrees, saturation and lightness from 0 to 1.
fn hsluv(rgb: [u8; 3]) -> [f64; 3] {
    let [lightness, u, v] = luv(rgb);
    let hue = if (v - u).abs() > 1e-4 && u.abs() > 1e-4 {
        (v.atan2(u).to_degrees() + 360.0) % 360.0
    } else {
        0.0
    };
    let chroma = (u * u + v * v).sqrt() * 100.0;
    let lightness = lightness * 100.0;
    let saturation = if (0.00000001..=99.9999999).contains(&lightness) {
        chroma / max_chroma(lightness, hue) * 100.0
    } else {
        0.0
    };
    [
        hue,
        (saturation / 100.0).clamp(0.0, 1.0),
        (lightness / 100.0).clamp(0.0, 1.0),
    ]
}

#[allow(clippy::excessive_precision)]
const XYZ_TO_RGB: [[f64; 3]; 3] = [
    [
        3.2409699419045214,
        -1.5373831775700935,
        -0.49861076029300328,
    ],
    [
        -0.96924363628087983,
        1.8759675015077207,
        0.041555057407175613,
    ],
    [
        0.055630079696993609,
        -0.20397695888897657,
        1.0569715142428786,
    ],
];

/// The largest chroma that still fits in RGB at this lightness and hue.
fn max_chroma(lightness: f64, hue: f64) -> f64 {
    let angle = hue / 360.0 * std::f64::consts::PI * 2.0;
    let cube = (lightness + 16.0).powi(3) / 1560896.0;
    let scaled = if cube > 0.008856451679035631 {
        cube
    } else {
        lightness / 903.2962962962963
    };
    let mut shortest = f64::MAX;
    for row in XYZ_TO_RGB {
        for side in [0.0, 1.0] {
            let top1 = (284517.0 * row[0] - 94839.0 * row[2]) * scaled;
            let top2 =
                (838422.0 * row[2] + 769860.0 * row[1] + 731718.0 * row[0]) * lightness * scaled
                    - 769860.0 * side * lightness;
            let bottom = (632260.0 * row[2] - 126452.0 * row[1]) * scaled + 126452.0 * side;
            let (slope, intercept) = (top1 / bottom, top2 / bottom);
            let length = intercept / (angle.sin() - slope * angle.cos());
            if length > 0.0 && length < shortest {
                shortest = length;
            }
        }
    }
    shortest
}

#[rustfmt::skip]
const INDEXED_TO_BASIC: [u8; 256] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
    0, 4, 4, 4, 12, 12, 2, 6, 4, 4, 12, 12, 2, 2, 6, 4,
    12, 12, 2, 2, 2, 6, 12, 12, 10, 10, 10, 10, 14, 12, 10, 10,
    10, 10, 10, 14, 1, 5, 4, 4, 12, 12, 3, 8, 4, 4, 12, 12,
    2, 2, 6, 4, 12, 12, 2, 2, 2, 6, 12, 12, 10, 10, 10, 10,
    14, 12, 10, 10, 10, 10, 10, 14, 1, 1, 5, 4, 12, 12, 1, 1,
    5, 4, 12, 12, 3, 3, 8, 4, 12, 12, 2, 2, 2, 6, 12, 12,
    10, 10, 10, 10, 14, 12, 10, 10, 10, 10, 10, 14, 1, 1, 1, 5,
    12, 12, 1, 1, 1, 5, 12, 12, 1, 1, 1, 5, 12, 12, 3, 3,
    3, 7, 12, 12, 10, 10, 10, 10, 14, 12, 10, 10, 10, 10, 10, 14,
    9, 9, 9, 9, 13, 12, 9, 9, 9, 9, 13, 12, 9, 9, 9, 9,
    13, 12, 9, 9, 9, 9, 13, 12, 11, 11, 11, 11, 7, 12, 10, 10,
    10, 10, 10, 14, 9, 9, 9, 9, 9, 13, 9, 9, 9, 9, 9, 13,
    9, 9, 9, 9, 9, 13, 9, 9, 9, 9, 9, 13, 9, 9, 9, 9,
    9, 13, 11, 11, 11, 11, 11, 15, 0, 0, 0, 0, 0, 0, 8, 8,
    8, 8, 8, 8, 7, 7, 7, 7, 7, 7, 15, 15, 15, 15, 15, 15,
];
