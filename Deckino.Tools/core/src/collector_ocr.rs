//! Set Annotation's "Suggest via OCR": reads the card's bottom strip (the collector line: rarity, number, set code,
//! language) with PaddleOCR's PP-OCRv6 models (oar-ocr, ONNX Runtime), and scores each candidate printing by what it
//! found. Guesses for review only. The models download on first use into $OAR_HOME (main sets it to the data folder).
//! Pre-M15 frames print no set code, and small or blurry cards read nothing.

use std::sync::Mutex;

use anyhow::{Context, Result, anyhow};
use image::RgbaImage;
use oar_ocr::prelude::{OAROCR, OAROCRBuilder, PpOcrV6Size};

use crate::camera_annotation::NormalizedPoint;
use crate::card_geometry::CardGeometryService;

/// The card rectified at twice the preview: its collector text ends up ~30 px tall.
const CARD_WIDTH: u32 = 1260;
const CARD_HEIGHT: u32 = 1760;
/// The bottom strip, as a fraction of the card's height: the collector line on every frame era.
const STRIP_TOP: f64 = 0.915;

/// Loaded on first use (and downloaded the first time on this PC); a failed load is tried again next time.
static ENGINE: Mutex<Option<OAROCR>> = Mutex::new(None);

/// The text read in the card's bottom strip, left to right, top to bottom. Blocking: call it off the UI thread.
pub fn read_collector_line(image: &RgbaImage, corners: &[NormalizedPoint]) -> Result<String> {
    let card = CardGeometryService::create_perspective_crop(image, corners, CARD_WIDTH, CARD_HEIGHT)?;
    let top = (CARD_HEIGHT as f64 * STRIP_TOP) as u32;
    let strip = image::DynamicImage::ImageRgba8(image::imageops::crop_imm(&card, 0, top, CARD_WIDTH, CARD_HEIGHT - top).to_image())
        .into_rgb8();
    let mut engine = ENGINE.lock().map_err(|_| anyhow!("The OCR engine failed earlier; restart the Toolbox."))?;
    if engine.is_none() {
        let built = OAROCRBuilder::pp_ocrv6(PpOcrV6Size::Small)
            .build()
            .context("Could not load the OCR models (they download from ModelScope on first use)")?;
        *engine = Some(built);
    }
    let pages = engine.as_ref().expect("engine loaded").predict(vec![strip])?;
    let words: Vec<&str> =
        pages.iter().flat_map(|page| &page.text_regions).filter_map(|region| region.text_with_confidence()).map(|(text, _)| text).collect();
    Ok(words.join(" "))
}

/// How well `text` names the printing, 0-3: the collector number 2 (1 when one digit is off), the set code 1 (0.5
/// when one letter is off), also when run into the language code ("FRAEN"). OCR's usual mix-ups (O/0, S/5, I/1, B/8,
/// Z/2, G/6) are undone first. Only the number's digits count, so a suffixed variant (553z serialized, 279p promo) ties
/// with the plain one: OCR can't see a plate or stamp, the set model can. A promo set (pFRA) prints its parent's code.
/// The List's "DIS-17" is printed as DIS 17.
pub fn collector_line_score(text: &str, set_code: &str, collector_number: &str) -> f64 {
    let (set_code, number) = match collector_number.split_once('-') {
        Some((original, number)) if set_code.eq_ignore_ascii_case("plst") => (original, number),
        _ => (set_code, collector_number),
    };
    let set_code = set_code.to_ascii_uppercase();
    let printed_code = match set_code.strip_prefix('P') {
        Some(parent) if parent.len() == 3 => parent.to_string(),
        _ => set_code,
    };
    let digits: String = number.chars().filter(char::is_ascii_digit).collect();
    let digits = digits.trim_start_matches('0');
    let words: Vec<String> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();

    // Each word with a digit, read as digits, and each run of real digits in it ("2013WheCo171").
    let number_score = words
        .iter()
        .filter(|word| word.chars().any(|c| c.is_ascii_digit()))
        .flat_map(|word| {
            let runs = word.split(|c: char| !c.is_ascii_digit()).filter(|run| !run.is_empty()).map(str::to_string);
            std::iter::once(word.chars().filter_map(as_digit).collect::<String>()).chain(runs)
        })
        .map(|read| {
            let read = read.trim_start_matches('0');
            match differences(read, digits) {
                _ if digits.is_empty() || read.is_empty() => 0.,
                Some(0) => 2.,
                Some(1) if digits.len() >= 3 => 1.,
                _ => 0.,
            }
        })
        .fold(0., f64::max);
    // "FRAEN": the set code run into the language code after it.
    let set_score = words
        .iter()
        .flat_map(|word| {
            let unglued = LANGUAGES.iter().find_map(|language| word.strip_suffix(language)).filter(|code| code.len() >= 2);
            std::iter::once(word.as_str()).chain(unglued)
        })
        .filter(|word| word.len() == printed_code.len())
        .map(|word| {
            let read: String = word.chars().map(as_letter).collect();
            match differences(&read, &printed_code) {
                Some(0) => 1.,
                Some(1) if printed_code.len() >= 3 => 0.5,
                _ => 0.,
            }
        })
        .fold(0., f64::max);
    number_score + set_score
}

/// The language codes printed after the set code.
const LANGUAGES: [&str; 11] = ["EN", "DE", "FR", "IT", "ES", "PT", "JP", "KO", "RU", "CS", "CT"];

/// A character read where a digit belongs.
fn as_digit(c: char) -> Option<char> {
    match c {
        '0'..='9' => Some(c),
        'O' | 'D' | 'Q' => Some('0'),
        'I' | 'L' => Some('1'),
        'Z' => Some('2'),
        'S' => Some('5'),
        'G' => Some('6'),
        'B' => Some('8'),
        _ => None,
    }
}

/// A character read where a letter belongs.
fn as_letter(c: char) -> char {
    match c {
        '0' => 'O',
        '1' => 'I',
        '2' => 'Z',
        '5' => 'S',
        '6' => 'G',
        '8' => 'B',
        _ => c,
    }
}

/// How many characters differ between two equally long texts; None when their lengths differ.
fn differences(a: &str, b: &str) -> Option<usize> {
    (a.len() == b.len()).then(|| a.chars().zip(b.chars()).filter(|(a, b)| a != b).count())
}
