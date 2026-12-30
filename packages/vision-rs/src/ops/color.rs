//! Colour conversions and pixel-wise operations.

use std::sync::LazyLock;

use super::round;
use crate::Image;

fn map_pixels(src: &Image, channels: usize, mut convert: impl FnMut(&[u8], &mut [u8])) -> Image {
    let mut out = Image::new(src.width(), src.height(), channels);
    let pixels = src.data().chunks_exact(src.channels());
    for (from, to) in pixels.zip(out.data_mut().chunks_exact_mut(channels)) {
        convert(from, to);
    }
    out
}

/// `COLOR_BGR2GRAY`
pub fn gray(bgr: &Image) -> Image {
    map_pixels(bgr, 1, |from, to| {
        let sum =
            u32::from(from[0]) * 3735 + u32::from(from[1]) * 19235 + u32::from(from[2]) * 9798;
        to[0] = ((sum + (1 << 14)) >> 15) as u8;
    })
}

/// `cv2.threshold` with `THRESH_BINARY`, or `THRESH_BINARY_INV` when `inverted`.
pub fn threshold(gray: &Image, limit: u8, inverted: bool) -> Image {
    map_pixels(gray, 1, |from, to| {
        to[0] = if (from[0] > limit) == inverted { 0 } else { 255 };
    })
}

pub fn invert(image: &Image) -> Image {
    let mut out = image.clone();
    for value in out.data_mut() {
        *value = !*value;
    }
    out
}

/// `adjust_levels(gray, 80, 220, 3.0)`, in single precision as NumPy computes it.
pub fn adjust_levels(gray: &Image) -> Image {
    static LEVELS: LazyLock<[u8; 256]> = LazyLock::new(|| {
        std::array::from_fn(|value| {
            let scaled = ((value as f32 - 80.0) * (255.0f64 / 140.0) as f32).clamp(0.0, 255.0);
            let curved = (scaled / 255.0).powf((1.0f64 / 3.0) as f32) * 255.0;
            curved.clamp(0.0, 255.0) as u8
        })
    });
    map_pixels(gray, 1, |from, to| to[0] = LEVELS[usize::from(from[0])])
}

/// `cv2.convertScaleAbs(image, alpha=1.5, beta=0)`
pub fn brighten(image: &Image) -> Image {
    let mut out = image.clone();
    for value in out.data_mut() {
        *value = (f32::from(*value) * 1.5).round_ties_even().min(255.0) as u8;
    }
    out
}

/// The hue (0-179), saturation and value of `COLOR_BGR2HSV`.
pub fn hsv(blue: u8, green: u8, red: u8) -> [u8; 3] {
    static DIVIDERS: LazyLock<[(i32, i32); 256]> = LazyLock::new(|| {
        std::array::from_fn(|i| {
            if i == 0 {
                return (0, 0);
            }
            let i = i as f64;
            (round(f64::from(255 << 12) / i), round(f64::from(180 << 12) / (6.0 * i)))
        })
    });
    let (b, g, r) = (i32::from(blue), i32::from(green), i32::from(red));
    let value = b.max(g).max(r);
    let range = value - b.min(g).min(r);
    let saturation = (range * DIVIDERS[value as usize].0 + (1 << 11)) >> 12;
    let turn = if value == r {
        g - b
    } else if value == g {
        b - r + 2 * range
    } else {
        r - g + 4 * range
    };
    let mut hue = (turn * DIVIDERS[range as usize].1 + (1 << 11)) >> 12;
    if hue < 0 {
        hue += 180;
    }
    [hue as u8, saturation as u8, value as u8]
}

/// `COLOR_BGR2LAB` followed by `COLOR_LAB2BGR`, both with OpenCV's integer tables.
pub fn lab_round_trip(bgr: &Image) -> Image {
    let tables = &*LAB;
    map_pixels(bgr, 3, |from, to| to.copy_from_slice(&tables.to_bgr(tables.to_lab(from))))
}

struct Lab {
    linear: [i32; 256],
    cube_root: Vec<i32>,
    to_xyz: [i32; 9],
    to_rgb: [i32; 9],
    /// Y and fY for each L.
    lightness: [(i32, i32); 256],
    gamma: Vec<u8>,
}

/// The D65 white point.
const WHITE: [f64; 3] = [0.950456, 1.0, 1.088754];
const XYZ_SHIFT: u32 = 12;
const BASE: i32 = 1 << 14;
const LOWEST_AB: i32 = -8145;

static LAB: LazyLock<Lab> = LazyLock::new(|| {
    const RGB_TO_XYZ: [f64; 9] =
        [0.412453, 0.357580, 0.180423, 0.212671, 0.715160, 0.072169, 0.019334, 0.119193, 0.950227];
    const XYZ_TO_RGB: [f64; 9] = [
        3.240479, -1.53715, -0.498535, -0.969256, 1.875991, 0.041556, 0.055648, -0.204043, 1.057311,
    ];
    let linear = std::array::from_fn(|i| {
        let x = f64::from(i as f32 / 255.0);
        let y =
            if x <= 809.0 / 20000.0 { x / (323.0 / 25.0) } else { ((x + 0.055) / 1.055).powf(2.4) };
        round(f64::from(255.0 * 8.0 * y as f32))
    });
    let cube_root = (0..256 * 3 / 2 * 8)
        .map(|i| {
            let x = (1.0 / (255.0 * 8.0)) as f32 * i as f32;
            let y = if x < 216.0 / 24389.0 {
                x.mul_add(841.0 / 108.0, 16.0 / 116.0)
            } else {
                cube_root(x)
            };
            round(f64::from((1 << 15) as f32 * y))
        })
        .collect();
    let scale = f64::from(1 << XYZ_SHIFT);
    // Columns in blue, green, red order.
    let to_xyz = std::array::from_fn(|i| {
        let (row, column) = (i / 3, i % 3);
        round(scale * RGB_TO_XYZ[row * 3 + 2 - column] / WHITE[row])
    });
    // Rows in red, green, blue order.
    let to_rgb = std::array::from_fn(|i| round(scale * XYZ_TO_RGB[i] * WHITE[i % 3]));
    let lightness = std::array::from_fn(|i| {
        let i = i as i32;
        if i <= 20 {
            let y = round(f64::from((i * BASE * 20 * 9) as f32 / (17 * 29 * 29 * 29) as f32));
            let f = BASE as f32 * (16.0f32 / 116.0 + (i * 5) as f32 / (3 * 17 * 29) as f32);
            (y, round(f64::from(f)))
        } else {
            let f = (i * 100 * BASE) as f32 / (255 * 116) as f32 + (16 * BASE) as f32 / 116.0;
            let y = round(f64::from(f * f * f / (i64::from(BASE) * i64::from(BASE)) as f32));
            (y, round(f64::from(f)))
        }
    });
    let gamma = (0..4096)
        .map(|i| {
            let x = f64::from((1.0 / 4096.0) as f32 * i as f32);
            let y = if x <= 7827.0 / 2_500_000.0 {
                x * (323.0 / 25.0)
            } else {
                x.powf(1.0 / 2.4) * 1.055 - 0.055
            };
            round(f64::from(255.0 * y as f32)).clamp(0, 255) as u8
        })
        .collect();
    Lab { linear, cube_root, to_xyz, to_rgb, lightness, gamma }
});

/// OpenCV's own cube root of a positive number, which cuts off the last bits instead of
/// rounding them.
fn cube_root(x: f32) -> f32 {
    let bits = x.to_bits();
    let exponent = ((bits >> 23) & 0xff) as i32 - 127;
    let mut shift = exponent % 3;
    if shift >= 0 {
        shift -= 3;
    }
    let exponent = (exponent - shift) / 3 - 1;
    let fraction = u64::from(bits & 0x7f_ffff) << 29;
    let x = f64::from_bits((((shift + 1023) as u64) << 52) | fraction);
    let [a1, a2, a3, a4, a5, a6, a7, a8, a9] = [
        0x4046_a09e_6653_ba70,
        0x4068_08f4_6c61_16e0,
        0x405d_ca97_439c_ae14,
        0x402a_dd70_d282_7500,
        0x3fc4_f15f_83f5_5d2d,
        0x402d_9e20_660e_db21,
        0x4062_ff15_c028_5815,
        0x4065_10d0_6a81_12ce,
        0x4040_fecb_c9e2_c375,
    ]
    .map(f64::from_bits);
    let root = ((((a1 * x + a2) * x + a3) * x + a4) * x + a5)
        / ((((a6 * x + a7) * x + a8) * x + a9) * x + 1.0);
    let fraction = ((root.to_bits() & 0x000f_ffff_ffff_ffff) >> 29) as u32;
    f32::from_bits((((exponent + 127) as u32) << 23) + fraction)
}

fn descale(value: i32, bits: u32) -> i32 {
    (value + (1 << (bits - 1))) >> bits
}

impl Lab {
    fn to_lab(&self, bgr: &[u8]) -> [u8; 3] {
        let [b, g, r] = [0, 1, 2].map(|c| self.linear[usize::from(bgr[c])]);
        let f = |row: usize| {
            let c = &self.to_xyz[row * 3..row * 3 + 3];
            self.cube_root[descale(b * c[0] + g * c[1] + r * c[2], XYZ_SHIFT) as usize]
        };
        let (x, y, z) = (f(0), f(1), f(2));
        let lightness = descale(296 * y - (16 * 255 * (1 << 15) + 50) / 100, 15);
        let a = descale(500 * (x - y) + 128 * (1 << 15), 15);
        let b = descale(200 * (y - z) + 128 * (1 << 15), 15);
        [lightness, a, b].map(|v| v.clamp(0, 255) as u8)
    }

    fn to_bgr(&self, lab: [u8; 3]) -> [u8; 3] {
        let [l, a, b] = lab.map(i32::from);
        let (y, fy) = self.lightness[l as usize];
        let from_f = |v: i32| {
            debug_assert!(v >= LOWEST_AB);
            if v <= 3390 {
                v * 108 / 841 - BASE * 16 / 116 * 108 / 841
            } else {
                (i64::from(v) * i64::from(v) / i64::from(BASE) * i64::from(v) / i64::from(BASE))
                    as i32
            }
        };
        let x = from_f(fy + ((5 * a * 53687 + (1 << 7)) >> 13) - 128 * BASE / 500);
        let z = from_f(fy - (((b * 41943 + (1 << 4)) >> 9) - 128 * BASE / 200 + 1));
        let channel = |row: usize| {
            let c = &self.to_rgb[row * 3..row * 3 + 3];
            let v = descale(c[0] * x + c[1] * y + c[2] * z, XYZ_SHIFT + 2);
            self.gamma[v.clamp(0, 4095) as usize]
        };
        [channel(2), channel(1), channel(0)]
    }
}
