use image::{imageops, GrayImage, Luma};
use std::{collections::BinaryHeap, f64::consts::PI};

#[derive(Clone, Copy)]
pub(super) struct Fingerprint {
    pub width: u32,
    pub height: u32,
    pub difference: u64,
    pub perceptual: u64,
}

pub(super) fn fingerprint(bytes: Vec<u8>) -> Result<Fingerprint, String> {
    let image = crate::media::decode_raster(bytes)?;
    let (width, height) = (image.width(), image.height());
    let small = image
        .resize_exact(32, 32, imageops::FilterType::Triangle)
        .to_rgba8();
    let gray = GrayImage::from_fn(32, 32, |x, y| {
        let rgba = small[(x, y)].0.map(u32::from);
        let luminance = (54 * rgba[0] + 183 * rgba[1] + 19 * rgba[2]) / 256;
        Luma([((luminance * rgba[3] + 255 * (255 - rgba[3])) / 255) as u8])
    });
    Ok(Fingerprint {
        width,
        height,
        difference: difference(&gray),
        perceptual: perceptual(&gray),
    })
}

fn difference(gray: &GrayImage) -> u64 {
    let image = imageops::resize(gray, 9, 8, imageops::FilterType::Triangle);
    let mut hash = 0;
    for y in 0..8 {
        for x in 0..8 {
            hash = (hash << 1) | u64::from(image[(x, y)].0[0] > image[(x + 1, y)].0[0]);
        }
    }
    hash
}

fn perceptual(gray: &GrayImage) -> u64 {
    // A separable DCT needs only the first eight frequencies along each axis.
    let basis: [[f64; 32]; 8] = std::array::from_fn(|freq| {
        std::array::from_fn(|x| ((2 * x + 1) as f64 * freq as f64 * PI / 64.).cos())
    });
    let horizontal: [[f64; 8]; 32] = std::array::from_fn(|y| {
        std::array::from_fn(|freq| {
            basis[freq]
                .iter()
                .enumerate()
                .map(|(x, value)| f64::from(gray[(x as u32, y as u32)].0[0]) * value)
                .sum()
        })
    });
    let mut coefficients = [0.; 64];
    for (i, value) in coefficients.iter_mut().enumerate().skip(1) {
        *value = basis[i / 8]
            .iter()
            .zip(&horizontal)
            .map(|(cos, row)| row[i % 8] * cos)
            .sum::<f64>();
    }
    let mut sorted = coefficients[1..].to_vec();
    sorted.sort_by(f64::total_cmp);
    let median = sorted[31];
    coefficients[1..]
        .iter()
        .fold(0, |hash, v| (hash << 1) | u64::from(*v > median + 1e-6))
}

pub(super) type Pair = (u32, usize, usize);

pub(super) fn matches(
    images: &[Fingerprint],
    threshold: u32,
    mut checkpoint: impl FnMut() -> Result<(), String>,
) -> Result<Vec<Pair>, String> {
    let mut pairs = BinaryHeap::new();
    for (i, left) in images.iter().enumerate() {
        checkpoint()?;
        for (j, right) in images.iter().enumerate().skip(i + 1) {
            let diff = (left.difference ^ right.difference).count_ones();
            let phash = (left.perceptual ^ right.perceptual).count_ones();
            if diff.max(phash) <= threshold {
                let score = (diff + phash, i, j);
                if pairs.len() < 150 {
                    pairs.push(score);
                } else if pairs.peek().is_some_and(|worst| score < *worst) {
                    *pairs.peek_mut().unwrap() = score;
                }
            }
        }
    }
    Ok(pairs.into_sorted_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resized_pattern_stays_close_in_both_hashes() {
        let image = GrayImage::from_fn(160, 100, |x, y| {
            Luma([if x < y || y > 65 { 30 } else { 235 }])
        });
        let encode = |img| {
            let mut bytes = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageLuma8(img)
                .write_to(&mut bytes, image::ImageFormat::Png)
                .unwrap();
            bytes.into_inner()
        };
        let smaller = imageops::resize(&image, 87, 55, imageops::FilterType::Triangle);
        let plain = GrayImage::from_pixel(160, 100, Luma([128]));
        let hashes = [
            fingerprint(encode(image)).unwrap(),
            fingerprint(encode(smaller)).unwrap(),
            fingerprint(encode(plain)).unwrap(),
        ];
        let found = matches(&hashes, 10, || Ok(())).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].1, found[0].2), (0, 1));
    }
}
