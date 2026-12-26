//! Illustrate each task with the user's cached Scryfall lands. Coordinates are
//! logical pixels in the same 460 × 250 artwork slot as the catalogue.
use super::{Arc, Model, RenderImage, Services};
use crate::{images, pages::sync::cached_land};
use image::{Rgba, RgbaImage, imageops::FilterType};

const MINT: Rgba<u8> = Rgba([87, 255, 222, 255]);
const LILAC: Rgba<u8> = Rgba([197, 150, 255, 255]);

fn tile(canvas: &mut RgbaImage, source: &RgbaImage, center: (f32, f32), angle: f32, highlight: bool) {
    let (sin, cos) = angle.to_radians().sin_cos();
    let w = source.width() as f32 / 4.;
    let h = source.height() as f32 / 4.;
    let radius = w.hypot(h) + 9.;
    for y in ((center.1 - radius) * 2.) as u32..(((center.1 + radius) * 2.) as u32).min(canvas.height()) {
        for x in ((center.0 - radius) * 2.) as u32..(((center.0 + radius) * 2.) as u32).min(canvas.width()) {
            let (dx, dy) = (x as f32 / 2. - center.0, y as f32 / 2. - center.1);
            let (u, v) = (dx * cos + dy * sin, dy * cos - dx * sin);
            let (a, b) = (u.abs() - w, v.abs() - h);
            let edge = (a + 9.).max(0.).hypot((b + 9.).max(0.));
            let pixel = if highlight && a.hypot(b) < 7. {
                if a.hypot(b) < 3. { MINT } else { LILAC }
            } else if highlight && a <= 1. && b <= 1. && (a >= -1. || b >= -1. || (v + h * 0.43).abs() < 1.) {
                MINT
            } else if edge < 9. && a < 0. && b < 0. {
                *source.get_pixel(((u + w) * 2.) as u32, ((v + h) * 2.) as u32)
            } else if edge < 10.5 {
                LILAC
            } else {
                continue;
            };
            canvas.put_pixel(x, y, pixel);
        }
    }
}

pub fn render(services: &Services, model: Model) -> anyhow::Result<Arc<RenderImage>> {
    let mut canvas = RgbaImage::new(920, 500);
    let land = |number| -> anyhow::Result<RgbaImage> {
        Ok(cached_land(services, number)?.resize_exact(288, 402, FilterType::Triangle).into_rgba8())
    };
    let mut check = (406., 207.);
    match model {
        Model::Finder => {
            let island = land("251")?;
            tile(&mut canvas, &RgbaImage::from_pixel(380, 388, Rgba([138, 83, 204, 95])), (115., 122.), -11., false);
            let photo = image::imageops::resize(&island, 244, 342, FilterType::Triangle);
            tile(&mut canvas, &photo, (115., 122.), -9., true);
            tile(&mut canvas, &island, (343., 122.), 0., false);
            for (x, y, pixel) in canvas.enumerate_pixels_mut() {
                let (a, b) = (x as f32 / 2. - 231., (y as f32 / 2. - 122.).abs());
                if a.abs() < 34. && b < 1. && x % 28 < 14 {
                    *pixel = LILAC;
                }
                if a.abs() < 8. && (b - (8. - a) * 0.68).abs() < 1.6 {
                    *pixel = MINT;
                }
            }
        }
        Model::Recognizer => {
            let swamp = land("252")?;
            let mut crop = image::imageops::crop_imm(&swamp, 23, 55, 242, 152).to_image();
            for (x, y, pixel) in crop.enumerate_pixels_mut() {
                let (a, b) = (x.abs_diff(121), y.abs_diff(76));
                if (74..=77).contains(&a) && (23..=44).contains(&b) || (41..=44).contains(&b) && (53..=77).contains(&a)
                {
                    *pixel = MINT;
                }
            }
            tile(
                &mut canvas,
                &image::imageops::resize(&crop, 352, 222, FilterType::Triangle),
                (114., 124.),
                -9.,
                false,
            );
            for (number, x, angle) in [("253", 352., 16.), ("251", 323., 6.)] {
                if let Ok(card) = land(number) {
                    tile(&mut canvas, &card, (x, 126.), angle, false);
                }
            }
            let mut matched = swamp;
            for (x, y, pixel) in matched.enumerate_pixels_mut() {
                if (21..=267).contains(&x)
                    && (53..=209).contains(&y)
                    && (!(25..=263).contains(&x) || !(57..=205).contains(&y))
                {
                    *pixel = MINT;
                }
            }
            tile(&mut canvas, &matched, (285., 121.), -8., false);
            check = (359., 201.);
        }
        Model::Set => {
            let original = cached_land(services, "253")?;
            let mountain = original.resize_exact(288, 402, FilterType::Triangle).into_rgba8();
            // The symbol on this full-art printing is in the bottom right.
            let (w, h) = (original.width(), original.height());
            let lens = original
                .crop_imm(w * 84 / 100, h * 84 / 100, (w / 10).max(1), (h * 7 / 100).max(1))
                .resize_exact(228, 228, FilterType::CatmullRom)
                .into_rgba8();
            for (x, y, angle) in [(119., 130., -17.), (168., 123., -6.), (222., 119., 8.)] {
                tile(&mut canvas, &mountain, (x, y), angle, false);
            }
            for (x, y, pixel) in canvas.enumerate_pixels_mut() {
                let (a, b) = (x as f32 / 2. - 377., y as f32 / 2. - 120.);
                let distance = a.hypot(b);
                let (dx, dy) = (x as f32 / 2. - 268., y as f32 / 2. - 201.);
                let border = dx.abs().max(dy.abs());
                let leader = (8. ..110.).contains(&dx)
                    && ((dy + dx * 1.85).abs() < 1.4 && dx < 67. && y % 18 < 10
                        || (dy + dx * 0.18).abs() < 0.8 && x % 18 < 10);
                if (7. ..9.).contains(&border) || leader {
                    *pixel = Rgba([255, 207, 131, 255]);
                }
                if distance < 57. {
                    *pixel = *lens.get_pixel(x - 640, y - 126);
                } else if distance < 63. {
                    *pixel = if distance < 60. { Rgba([37, 14, 54, 255]) } else { LILAC };
                }
            }
            check = (418., 171.);
        }
    }
    for (x, y, pixel) in canvas.enumerate_pixels_mut() {
        let (a, b) = (x as f32 / 2. - check.0, y as f32 / 2. - check.1);
        let d = a.hypot(b);
        if d <= 20. {
            let tick = (-10. ..=11.).contains(&a) && (b - 6. + (a + 3.).abs() * 0.9).abs() < 2.;
            *pixel = if tick || d > 18. { MINT } else { Rgba([9, 69, 61, 255]) };
        }
    }
    Ok(images::from_rgba(canvas))
}
