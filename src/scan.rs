use windows::{
    Globalization::Language,
    Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
    Win32::{Foundation::*, Graphics::Gdi::*},
    core::{HSTRING, Result},
};

use std::{fs, path::Path};

use crate::tiers::{CardStats, Tiers};

pub fn english_ocr() -> Result<OcrEngine> {
    let english = Language::CreateLanguage(&HSTRING::from("en-US"))?;
    OcrEngine::TryCreateFromLanguage(&english)
}

/// Offers show three cards, or four with an extra-choice effect.
pub const CARD_COUNTS: [usize; 2] = [3, 4];

/// Measured on live 3840x1440 offers (HUD GlobalScale 0.25): cards sit 490 px apart,
/// 424 px wide, spanning about 18%-66% of the window height, centred as a row whether there
/// are three or four.
pub fn card_centers(width: i32, height: i32, count: usize) -> Vec<i32> {
    let spacing = (height * 34 / 100).min(width / 4);
    (0..count)
        .map(|index| width / 2 + (2 * index as i32 - (count as i32 - 1)) * spacing / 2)
        .collect()
}

/// One card's title crop and what OCR read from it, kept so failed reads can be saved.
#[derive(Default)]
pub struct Sample {
    pixels: Vec<u8>,
    width: i32,
    height: i32,
    lines: Vec<String>,
    matched: bool,
}

pub fn scan(
    engine: &OcrEngine,
    tiers: &Tiers,
    game: RECT,
    count: usize,
) -> Result<(Vec<Option<CardStats>>, Vec<Sample>)> {
    (0..count)
        .map(|index| read_card(engine, tiers, game, count, index))
        .collect::<Result<Vec<_>>>()
        .map(|cards| cards.into_iter().unzip())
}

/// Cheap check for the augment offer: OCR one title per layout and return the card count of the
/// layout that matched. A wrong layout's crop straddles two titles and reads nothing.
pub fn cards_open(engine: &OcrEngine, tiers: &Tiers, game: RECT) -> Option<usize> {
    CARD_COUNTS
        .into_iter()
        .find(|&count| matches!(read_card(engine, tiers, game, count, 1), Ok((Some(_), _))))
}

/// Text OCR returned for every card, for the log and for spotting a changed offer.
pub fn describe(samples: &[Sample]) -> String {
    samples
        .iter()
        .enumerate()
        .map(|(index, sample)| {
            format!(
                "card {} {}: {:?}",
                index + 1,
                if sample.matched { "ok" } else { "MISS" },
                sample.lines.join(" | ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Writes each card's crop (BMP) and OCR text under `dir`, prefixed with `stamp`.
pub fn save_samples(dir: &Path, stamp: &str, samples: &[Sample]) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    for (index, sample) in samples.iter().enumerate() {
        let status = if sample.matched { "ok" } else { "miss" };
        let base = dir.join(format!("{stamp}-card{}-{status}", index + 1));
        fs::write(base.with_extension("txt"), sample.lines.join("\n"))?;
        if !sample.pixels.is_empty() {
            fs::write(
                base.with_extension("bmp"),
                bmp(&sample.pixels, sample.width, sample.height),
            )?;
        }
    }
    Ok(())
}

/// 32-bit top-down BMP from BGRA pixels.
fn bmp(pixels: &[u8], width: i32, height: i32) -> Vec<u8> {
    let mut file = Vec::with_capacity(54 + pixels.len());
    file.extend_from_slice(b"BM");
    file.extend_from_slice(&(54 + pixels.len() as u32).to_le_bytes());
    file.extend_from_slice(&0u32.to_le_bytes());
    file.extend_from_slice(&54u32.to_le_bytes());
    file.extend_from_slice(&40u32.to_le_bytes());
    file.extend_from_slice(&width.to_le_bytes());
    file.extend_from_slice(&(-height).to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&32u16.to_le_bytes());
    file.extend_from_slice(&[0; 24]);
    file.extend_from_slice(pixels);
    file
}

fn read_card(
    engine: &OcrEngine,
    tiers: &Tiers,
    game: RECT,
    count: usize,
    index: usize,
) -> Result<(Option<CardStats>, Sample)> {
    let width = game.right - game.left;
    let height = game.bottom - game.top;
    let centers = card_centers(width, height, count);
    // Stay inside one card so neighbouring titles never leak into the read.
    let crop_width = (height * 28 / 100).min((centers[1] - centers[0]) * 94 / 100);
    let crop_height = height * 19 / 100;
    let top = game.top + height * 33 / 100;
    let left = game.left + centers[index] - crop_width / 2;
    let Some(pixels) = capture(left, top, crop_width, crop_height) else {
        return Ok((None, Sample::default()));
    };
    let writer = DataWriter::new()?;
    writer.WriteBytes(&pixels)?;
    let buffer = writer.DetachBuffer()?;
    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        crop_width,
        crop_height,
        BitmapAlphaMode::Ignore,
    )?;
    let result = engine.RecognizeAsync(&bitmap)?.join()?;
    let mut lines = Vec::new();
    for line in result.Lines()? {
        lines.push(line.Text()?.to_string_lossy());
    }
    let stats = best_title(tiers, &lines);
    let sample = Sample {
        pixels,
        width: crop_width,
        height: crop_height,
        lines,
        matched: stats.is_some(),
    };
    Ok((stats, sample))
}

/// The most confident title among the OCR lines. Adjacent lines are also tried joined, because
/// the glow on a hovered card can split its title ("In" / "rnal Conduit").
fn best_title(tiers: &Tiers, lines: &[String]) -> Option<CardStats> {
    let joined = lines.windows(2).map(|pair| pair.join(" "));
    lines
        .iter()
        .cloned()
        .chain(joined)
        .filter_map(|text| tiers.recognize(&text))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(stats, _)| stats)
}

fn capture(x: i32, y: i32, width: i32, height: i32) -> Option<Vec<u8>> {
    if width <= 0 || height <= 0 {
        return None;
    }
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        let mut pixels = vec![0; (width * height * 4) as usize];
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut rows = 0;
        if !memory.is_invalid() && !bitmap.is_invalid() {
            let original = SelectObject(memory, bitmap.into());
            let copied = BitBlt(memory, 0, 0, width, height, Some(screen), x, y, SRCCOPY);
            SelectObject(memory, original);
            if copied.is_ok() {
                rows = GetDIBits(
                    memory,
                    bitmap,
                    0,
                    height as u32,
                    Some(pixels.as_mut_ptr().cast()),
                    &mut info,
                    DIB_RGB_COLORS,
                );
            }
        }
        if !bitmap.is_invalid() {
            let _ = DeleteObject(bitmap.into());
        }
        if !memory.is_invalid() {
            let _ = DeleteDC(memory);
        }
        ReleaseDC(None, screen);
        (rows == height).then_some(pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_measured_card_centres() {
        // Live 3840x1440 offers: three cards at 1430/1920/2410, four at 1184/1674/2164/2654.
        assert_eq!(card_centers(3840, 1440, 3), [1431, 1920, 2409]);
        assert_eq!(card_centers(3840, 1440, 4), [1187, 1676, 2164, 2653]);
    }

    #[test]
    fn reads_titles_from_real_ocr_lines() {
        let data: crate::tiers::Dataset =
            serde_json::from_str(include_str!("../data/augments.json")).unwrap();
        let tiers = data.tiers();
        let read = |lines: &[&str]| {
            let lines: Vec<String> = lines.iter().map(|line| line.to_string()).collect();
            best_title(&tiers, &lines).map(|card| data.augment_name(card))
        };
        // OCR output saved from live offers.
        let split = [
            "In",
            "rnal Conduit",
            "Damage Speed",
            "Your Abili es apply stacking Burn that",
        ];
        assert_eq!(read(&split), Some("Infernal Conduit"));
        let quest = [
            "Urf's Champion",
            "General Damage",
            "QUEST: Score 18 takedowns.",
        ];
        assert_eq!(read(&quest), Some("Quest: Urf's Champion"));
        assert_eq!(read(&["Clown College", "Utility"]), Some("Clown College"));
        assert_eq!(read(&["damage and", "ward.", "Gain Move Sp"]), None);
    }
}
