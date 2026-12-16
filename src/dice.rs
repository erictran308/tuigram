//! A die's face, drawn here. Telegram's dice are animations of the throw,
//! whose stills show the die in the air, and the emoji font has one 🎲, so a
//! die that landed shows the face it rolled: flat, as a terminal draws it,
//! with a red 1 as on Telegram's die.

use image::{Rgba, RgbaImage};

/// The die: other games' emoji (🎯, 🏀…) roll too in Telegram's apps, but
/// only this one is sent as a roll here.
pub const EMOJI: &str = "🎲";

/// Whether what was written is a lone 🎲, which Telegram's apps send as a
/// roll of the die rather than as text; with or without the selector that
/// asks for its picture.
pub fn rolls(text: &str) -> bool {
    text.strip_suffix('\u{fe0f}').unwrap_or(text) == EMOJI
}

/// Where a face's pips are, by value, on a 3×3 grid around its middle.
fn pips(value: u8) -> &'static [(i8, i8)] {
    match value {
        1 => &[(0, 0)],
        2 => &[(-1, -1), (1, 1)],
        3 => &[(-1, -1), (0, 0), (1, 1)],
        4 => &[(-1, -1), (1, -1), (-1, 1), (1, 1)],
        5 => &[(-1, -1), (1, -1), (0, 0), (-1, 1), (1, 1)],
        6 => &[(-1, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (1, 1)],
        _ => &[],
    }
}

const FACE: [f32; 3] = [0.98, 0.98, 1.0];
const INK: [f32; 3] = [0.13, 0.13, 0.16];
const RED: [f32; 3] = [0.86, 0.13, 0.17];

/// Shares of the side: the face's edges (it leaves room under itself for
/// its shadow), its corners' radius, and how far the pips are from the middle.
const LEFT: f32 = 0.07;
const RIGHT: f32 = 0.93;
const TOP: f32 = 0.05;
const BOTTOM: f32 = 0.91;
const RADIUS: f32 = 0.2;
const SPREAD: f32 = 0.24;

/// The face of a die showing `value`, 1 to 6, `side` pixels square with a
/// soft shadow under it, the rest clear, so the pane shows around it.
pub fn face(value: u8, side: u32) -> RgbaImage {
    let s = side as f32;
    let (left, right, top, bottom) = (LEFT * s, RIGHT * s, TOP * s, BOTTOM * s);
    let radius = RADIUS * s;
    let middle = ((left + right) / 2.0, (top + bottom) / 2.0);
    let (pip, ink) = match value {
        1 => (0.12 * s, RED),
        _ => (0.085 * s, INK),
    };
    let shadow = 0.04 * s;
    let bevel = 0.04 * s;
    RgbaImage::from_fn(side, side, |x, y| {
        let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
        let mut pixel = [0.0; 4];
        let below = rounded(x, y - shadow, left, top, right, bottom, radius);
        over(
            &mut pixel,
            [0.0; 3],
            0.3 * (1.0 - below / shadow).clamp(0.0, 1.0),
        );
        let edge = rounded(x, y, left, top, right, bottom, radius);
        // Lit from the top left, a little darker toward its rim.
        let lit = 1.0 - 0.1 * ((x - left) + (y - top)) / ((right - left) + (bottom - top));
        let shade = lit * (0.86 + 0.14 * (-edge / bevel).clamp(0.0, 1.0));
        over(&mut pixel, FACE.map(|c| c * shade), covered(edge));
        for &(i, j) in pips(value) {
            let (px, py) = (
                middle.0 + f32::from(i) * SPREAD * s,
                middle.1 + f32::from(j) * SPREAD * s,
            );
            let from = ((x - px).powi(2) + (y - py).powi(2)).sqrt();
            over(&mut pixel, ink, covered(from - pip));
        }
        let alpha = pixel[3];
        let straight = |c: f32| (c / alpha.max(f32::EPSILON) * 255.0).round() as u8;
        Rgba([
            straight(pixel[0]),
            straight(pixel[1]),
            straight(pixel[2]),
            (alpha * 255.0).round() as u8,
        ])
    })
}

/// How far `(x, y)` is outside a rectangle with corners rounded by `radius`:
/// below 0 inside it.
fn rounded(x: f32, y: f32, left: f32, top: f32, right: f32, bottom: f32, radius: f32) -> f32 {
    let (cx, cy) = ((left + right) / 2.0, (top + bottom) / 2.0);
    let dx = ((x - cx).abs() - ((right - left) / 2.0 - radius)).max(0.0);
    let dy = ((y - cy).abs() - ((bottom - top) / 2.0 - radius)).max(0.0);
    (dx * dx + dy * dy).sqrt() - radius
}

/// How much of a pixel a shape `distance` pixels outside its edge covers,
/// so edges are smooth.
fn covered(distance: f32) -> f32 {
    (0.5 - distance).clamp(0.0, 1.0)
}

/// Lays `color` at `alpha` over a premultiplied `pixel`.
fn over(pixel: &mut [f32; 4], color: [f32; 3], alpha: f32) {
    let keep = 1.0 - alpha;
    for c in 0..3 {
        pixel[c] = color[c] * alpha + pixel[c] * keep;
    }
    pixel[3] = alpha + pixel[3] * keep;
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIDE: u32 = 200;

    /// The pixel at a spot of the 3×3 grid pips go on.
    fn spot(image: &RgbaImage, i: i32, j: i32) -> Rgba<u8> {
        let s = SIDE as f32;
        let x = (LEFT + RIGHT) / 2.0 * s + i as f32 * SPREAD * s;
        let y = (TOP + BOTTOM) / 2.0 * s + j as f32 * SPREAD * s;
        *image.get_pixel(x as u32, y as u32)
    }

    fn inked(pixel: Rgba<u8>) -> bool {
        pixel[0] < 128 || pixel[1] < 128
    }

    #[test]
    fn each_face_has_as_many_pips_as_it_rolled_laid_out_as_on_a_die() {
        let grid: Vec<(i32, i32)> = (-1..=1)
            .flat_map(|j| (-1..=1).map(move |i| (i, j)))
            .collect();
        for value in 1..=6 {
            let face = face(value, SIDE);
            let pips: Vec<(i32, i32)> = (grid.iter().copied())
                .filter(|&(i, j)| inked(spot(&face, i, j)))
                .collect();
            assert_eq!(pips.len(), usize::from(value), "{value}: {pips:?}");
            // An odd number has the middle one, and a face looks the same
            // turned upside down.
            assert_eq!(pips.contains(&(0, 0)), value % 2 == 1, "{value}");
            for &(i, j) in &pips {
                assert!(pips.contains(&(-i, -j)), "{value}: {pips:?}");
            }
        }
        let six = face(6, SIDE);
        assert!(inked(spot(&six, -1, 0)) && inked(spot(&six, 1, 0)));
        assert!(!inked(spot(&six, 0, -1)), "two columns of three");
    }

    #[test]
    fn a_one_is_red_and_the_rest_are_black_on_white() {
        let one = spot(&face(1, SIDE), 0, 0);
        assert!(one[0] > 180 && one[1] < 80, "red: {one:?}");
        let five = spot(&face(5, SIDE), 0, 0);
        assert!(
            five[0] < 80 && five[1] < 80 && five[2] < 80,
            "black: {five:?}"
        );
        let blank = spot(&face(2, SIDE), 0, 0);
        assert!(blank.0.iter().all(|&c| c > 200), "white: {blank:?}");
    }

    #[test]
    fn around_the_face_the_pane_shows_through() {
        let face = face(3, SIDE);
        for (x, y) in [(0, 0), (SIDE - 1, 0), (0, SIDE - 1), (SIDE - 1, SIDE - 1)] {
            assert_eq!(face.get_pixel(x, y)[3], 0, "({x}, {y}) is clear");
        }
        let under = face.get_pixel(SIDE / 2, SIDE - 4)[3];
        assert!(under > 0 && under < 255, "its shadow, faint: {under}");
    }
}
