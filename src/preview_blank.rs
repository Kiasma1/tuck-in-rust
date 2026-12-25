/// Detect uniformly light backgrounds in static web screenshots. Inspect
/// every pixel so a small mark or thin text can still count as content.
pub(super) fn is_blank_web(image: &crate::scene::ColorImage) -> bool {
    let mut min = [u8::MAX; 3];
    let mut max = [0; 3];
    for pixel in &image.pixels {
        let [red, green, blue, alpha] = pixel.to_array();
        let rgb = [red, green, blue];
        let darkest = red.min(green).min(blue);
        let lightest = red.max(green).max(blue);
        if alpha != u8::MAX || darkest < 224 || lightest - darkest > 14 {
            return false;
        }
        for channel in 0..3 {
            min[channel] = min[channel].min(rgb[channel]);
            max[channel] = max[channel].max(rgb[channel]);
            if max[channel] - min[channel] > 8 {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{Color32, ColorImage};

    #[test]
    fn treats_uniform_and_nearly_uniform_light_backgrounds_as_blank() {
        for color in [
            Color32::WHITE,
            Color32::from_gray(239),
            Color32::from_rgb(249, 247, 240),
        ] {
            assert!(is_blank_web(&ColorImage::new([20, 10], color)));
        }
        let mut image = ColorImage::new([20, 10], Color32::WHITE);
        image.pixels[100..].fill(Color32::from_gray(247));
        assert!(is_blank_web(&image));
    }

    #[test]
    fn retains_sparse_marks_visible_sidebars_and_dark_backgrounds() {
        let mut image = ColorImage::new([20, 10], Color32::WHITE);
        for color in [
            Color32::BLACK,
            Color32::from_gray(245),
            Color32::from_rgb(239, 240, 251),
        ] {
            image.pixels[199] = color;
            assert!(!is_blank_web(&image));
        }
        image.pixels[199] = Color32::WHITE;
        for row in image.pixels.as_chunks_mut::<20>().0 {
            row[0] = Color32::from_gray(235);
        }
        assert!(!is_blank_web(&image));
        assert!(!is_blank_web(&ColorImage::new(
            [20, 10],
            Color32::from_rgb(18, 24, 34),
        )));
    }
}
