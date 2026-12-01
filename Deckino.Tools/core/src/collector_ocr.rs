//! Set Annotation's "Suggest via OCR": reads the card's bottom strip (the collector line: rarity, number, set code,
//! language) with Windows' own OCR, and scores each candidate printing by what it found. Guesses for review only.
//! Reads only on cards ~335+ px wide in the photo (measured 2026-11-30), and pre-M15 frames print no set code.

use anyhow::{Context, Result};
use image::RgbaImage;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;
use windows::core::HSTRING;

use crate::camera_annotation::NormalizedPoint;
use crate::card_geometry::CardGeometryService;

/// The card rectified at twice the preview: its collector text ends up ~30 px tall, which the OCR wants.
const CARD_WIDTH: u32 = 1260;
const CARD_HEIGHT: u32 = 1760;
/// The bottom strip, as a fraction of the card's height: the collector line on every frame era.
const STRIP_TOP: f64 = 0.915;

/// The text Windows reads in the card's bottom strip. Blocking (~100 ms): call it off the UI thread.
pub fn read_collector_line(image: &RgbaImage, corners: &[NormalizedPoint]) -> Result<String> {
    let card = CardGeometryService::create_perspective_crop(image, corners, CARD_WIDTH, CARD_HEIGHT)?;
    let top = (CARD_HEIGHT as f64 * STRIP_TOP) as u32;
    let strip = image::imageops::crop_imm(&card, 0, top, CARD_WIDTH, CARD_HEIGHT - top).to_image();
    let mut bgra = strip.into_raw();
    bgra.chunks_exact_mut(4).for_each(|pixel| pixel.swap(0, 2));

    let engine = OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(&HSTRING::from("en-US"))?)
        .or_else(|_| OcrEngine::TryCreateFromUserProfileLanguages())
        .context("Windows OCR isn't available: add English under Settings > Time & language > Language.")?;
    let buffer = CryptographicBuffer::CreateFromByteArray(&bgra)?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        CARD_WIDTH as i32,
        (CARD_HEIGHT - top) as i32,
    )?;
    Ok(engine.RecognizeAsync(&bitmap)?.join()?.Text()?.to_string())
}

/// How well `text` names the printing, 0-3: 2 when one of its numbers is the collector number (leading zeros
/// dropped), 1 when one of its words is the set code. The List's "DIS-17" is printed as DIS 17.
pub fn collector_line_score(text: &str, set_code: &str, collector_number: &str) -> u32 {
    let (set_code, number) = match collector_number.split_once('-') {
        Some((original, number)) if set_code.eq_ignore_ascii_case("plst") => (original, number),
        _ => (set_code, collector_number),
    };
    let number = number.trim_start_matches('0');
    let words: Vec<&str> = text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|word| !word.is_empty()).collect();
    let number_read = words.iter().any(|word| {
        // OCR reads a zero as the letter O in "O183".
        word.chars().any(|c| c.is_ascii_digit())
            && word.replace(['O', 'o'], "0").trim_start_matches('0').eq_ignore_ascii_case(number)
    });
    let set_read = words.iter().any(|word| word.eq_ignore_ascii_case(set_code));
    2 * u32::from(number_read) + u32::from(set_read)
}

