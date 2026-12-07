use std::{fs, io::Cursor, path::Path};

use image::{DynamicImage, ImageEncoder, ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};

use super::super::SourceClass;

pub(super) struct Fixture {
    pub name: &'static str,
    pub bytes: Vec<u8>,
    pub class: SourceClass,
}

fn png(image: DynamicImage) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, ImageFormat::Png).unwrap();
    bytes.into_inner()
}

fn pattern(size: u32) -> Vec<u8> {
    png(DynamicImage::ImageRgb8(RgbImage::from_fn(
        size,
        size,
        |x, y| Rgb([(x / 4) as u8, (y / 4) as u8, ((x + y) / 7) as u8]),
    )))
}

pub(super) fn fixtures(root: &Path) -> Vec<Fixture> {
    let mut standard = pattern(1200);
    assert!(standard.len() <= 512 * 1024);
    standard.resize(512 * 1024, 0);
    let mut hires = pattern(4096);
    assert!(hires.len() <= 8 * 1024 * 1024);
    hires.resize(8 * 1024 * 1024, 0);
    let entropy = png(DynamicImage::ImageRgb8(RgbImage::from_fn(
        4096,
        4096,
        |x, y| {
            let mut value = u64::from(x / 4) + u64::from(y / 4) * 1024 + 1;
            value ^= value >> 12;
            value ^= value << 25;
            value ^= value >> 27;
            let value = value.wrapping_mul(2685821657736338717);
            Rgb([value as u8, (value >> 8) as u8, (value >> 16) as u8])
        },
    )));
    assert!(
        entropy.len() <= 8 * 1024 * 1024,
        "high entropy input still within accepted bytes"
    );
    let alpha = png(DynamicImage::ImageRgba8(RgbaImage::from_fn(
        1200,
        1200,
        |x, y| Rgba([200, (y / 6) as u8, (x / 6) as u8, (x / 5) as u8]),
    )));
    let gradient = png(DynamicImage::ImageRgb8(RgbImage::from_fn(
        1200,
        1200,
        |x, y| Rgb([(x / 40) as u8, (y / 40) as u8, ((x + y) / 80) as u8]),
    )));
    let (oriented, profile) = oriented_and_profile();
    let mut fixtures = vec![
        Fixture {
            name: "max-rgba16-oriented-p3",
            bytes: maximum_profile_alpha(),
            class: SourceClass::Hires,
        },
        Fixture {
            name: "small",
            bytes: pattern(300),
            class: SourceClass::Standard,
        },
        Fixture {
            name: "max-standard",
            bytes: standard,
            class: SourceClass::Standard,
        },
        Fixture {
            name: "max-hires",
            bytes: hires,
            class: SourceClass::Hires,
        },
        Fixture {
            name: "high-entropy",
            bytes: entropy,
            class: SourceClass::Hires,
        },
        Fixture {
            name: "alpha",
            bytes: alpha,
            class: SourceClass::Hires,
        },
        Fixture {
            name: "dark-gradient",
            bytes: gradient,
            class: SourceClass::Standard,
        },
        Fixture {
            name: "orientation",
            bytes: oriented,
            class: SourceClass::Hires,
        },
        Fixture {
            name: "display-p3",
            bytes: profile,
            class: SourceClass::Hires,
        },
    ];
    for (name, file) in [
        ("photo", "cover-photo.jpg"),
        ("colored-text", "colored-text.png"),
        ("animated-gif", "animated.gif"),
        ("animated-webp", "animated-offset.webp"),
        ("cmyk-photo", "cmyk-photo.jpg"),
        ("playlist-card", "playlist-card.png"),
        ("playlist-detail", "playlist-detail.png"),
    ] {
        fixtures.push(Fixture {
            name,
            bytes: fs::read(root.join(file))
                .expect("prepare public/generated qualification fixtures first"),
            class: SourceClass::Hires,
        });
    }
    fixtures
}

fn maximum_profile_alpha() -> Vec<u8> {
    let mut raw = Vec::with_capacity(4096 * 4096 * 8);
    for y in 0..4096_u32 {
        for x in 0..4096_u32 {
            for channel in [
                ((x / 16) % 256) * 257,
                ((y / 16) % 256) * 257,
                (((x + y) / 32) % 256) * 257,
                ((x / 32) % 256) * 257,
            ] {
                raw.extend_from_slice(&(channel as u16).to_ne_bytes());
            }
        }
    }
    let mut encoded = Vec::new();
    let mut encoder = image::codecs::png::PngEncoder::new(&mut encoded);
    encoder
        .set_icc_profile(moxcms::ColorProfile::new_display_p3().encode().unwrap())
        .unwrap();
    encoder
        .set_exif_metadata(vec![
            73, 73, 42, 0, 8, 0, 0, 0, 1, 0, 18, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
        ])
        .unwrap();
    encoder
        .write_image(&raw, 4096, 4096, image::ExtendedColorType::Rgba16)
        .unwrap();
    assert!(encoded.len() <= 8 * 1024 * 1024);
    encoded
}

fn oriented_and_profile() -> (Vec<u8>, Vec<u8>) {
    let mut oriented = Vec::new();
    let image = RgbImage::from_fn(1200, 600, |x, y| Rgb([(x / 5) as u8, (y / 3) as u8, 90]));
    let mut encoder = image::codecs::png::PngEncoder::new(&mut oriented);
    encoder
        .set_exif_metadata(vec![
            73, 73, 42, 0, 8, 0, 0, 0, 1, 0, 18, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
        ])
        .unwrap();
    encoder
        .write_image(image.as_raw(), 1200, 600, image::ExtendedColorType::Rgb8)
        .unwrap();
    let mut profile = Vec::new();
    let mut encoder = image::codecs::png::PngEncoder::new(&mut profile);
    encoder
        .set_icc_profile(moxcms::ColorProfile::new_display_p3().encode().unwrap())
        .unwrap();
    encoder
        .write_image(image.as_raw(), 1200, 600, image::ExtendedColorType::Rgb8)
        .unwrap();
    (oriented, profile)
}
