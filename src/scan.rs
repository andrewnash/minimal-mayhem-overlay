use windows::{
    Globalization::Language,
    Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
    Win32::{Foundation::*, Graphics::Gdi::*},
    core::{HSTRING, Result},
};

use std::{fs, path::Path, slice};

use crate::tiers::{CardStats, Tiers};

/// Creates `count` independent `OcrEngine` instances so each card can run `RecognizeAsync`
/// concurrently (a single `OcrEngine` rejects overlapping calls with `0x80004004`).
pub fn english_ocr_pool(count: usize) -> Result<Vec<OcrEngine>> {
    let english = Language::CreateLanguage(&HSTRING::from("en-US"))?;
    (0..count.max(1))
        .map(|_| OcrEngine::TryCreateFromLanguage(&english))
        .collect()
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

/// Which card slot (0..count) contains screen point `(x, y)` on a `count`-card offer, if any.
/// Used when an offer closes to infer which augment the player clicked.
pub fn card_slot_at(game: RECT, count: usize, x: i32, y: i32) -> Option<usize> {
    let width = game.right - game.left;
    let height = game.bottom - game.top;
    if width <= 0 || height <= 0 || count == 0 {
        return None;
    }
    let rel_x = x - game.left;
    let rel_y = y - game.top;
    // Card body spans ~16%–76% of the game window height (below the header, above reroll buttons).
    if rel_y < height * 16 / 100 || rel_y > height * 76 / 100 {
        return None;
    }
    let centers = card_centers(width, height, count);
    let half = ((height * 30 / 100).min(width / 4)) / 2;
    centers
        .iter()
        .enumerate()
        .find(|(_, center)| (rel_x - **center).abs() <= half)
        .map(|(index, _)| index)
}

/// Screen rectangle of one card's title crop. Stays inside one card so neighbouring titles
/// never leak into the read.
fn card_rect(game: RECT, count: usize, index: usize) -> RECT {
    let width = game.right - game.left;
    let height = game.bottom - game.top;
    let centers = card_centers(width, height, count);
    let crop_width = (height * 28 / 100).min((centers[1] - centers[0]) * 94 / 100);
    let crop_height = height * 19 / 100;
    let top = game.top + height * 33 / 100;
    let left = game.left + centers[index] - crop_width / 2;
    RECT {
        left,
        top,
        right: left + crop_width,
        bottom: top + crop_height,
    }
}

/// Horizontal strip covering every title crop of both layouts, so one `BitBlt` serves all cards.
pub fn strip_rect(game: RECT) -> Option<RECT> {
    if game.right - game.left < 8 || game.bottom - game.top < 8 {
        return None;
    }
    let widest = *CARD_COUNTS.last()?;
    let first = card_rect(game, widest, 0);
    let last = card_rect(game, widest, widest - 1);
    let rect = RECT {
        left: first.left,
        top: first.top,
        right: last.right,
        bottom: first.bottom,
    };
    (rect.right > rect.left && rect.bottom > rect.top).then_some(rect)
}

/// BGRA pixels of the captured strip, valid until the next capture.
pub struct StripView<'a> {
    pub pixels: &'a [u8],
    pub rect: RECT,
}

/// Reusable GDI memory DC + DIB section. The bitmap is only reallocated when the strip size
/// changes, so a capture is a single `BitBlt` straight into memory we can read directly.
pub struct StripCapturer {
    memory: HDC,
    bitmap: HBITMAP,
    original: HGDIOBJ,
    bits: *mut u8,
    size: (i32, i32),
}

// GDI handles may move between threads as long as one thread uses them at a time, which
// `&mut self` guarantees.
unsafe impl Send for StripCapturer {}

impl Default for StripCapturer {
    fn default() -> Self {
        Self::new()
    }
}

impl StripCapturer {
    pub fn new() -> Self {
        Self {
            memory: HDC::default(),
            bitmap: HBITMAP::default(),
            original: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
            size: (0, 0),
        }
    }

    /// One `BitBlt` of the strip into the reused buffer.
    pub fn capture_strip(&mut self, game: RECT) -> Option<StripView<'_>> {
        let rect = strip_rect(game)?;
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        self.ensure(width, height)?;
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return None;
            }
            let copied = BitBlt(
                self.memory,
                0,
                0,
                width,
                height,
                Some(screen),
                rect.left,
                rect.top,
                SRCCOPY,
            );
            ReleaseDC(None, screen);
            copied.ok()?;
            // Make sure GDI has finished writing before the DIB bits are read.
            let _ = GdiFlush();
            Some(StripView {
                pixels: slice::from_raw_parts(self.bits, (width * height * 4) as usize),
                rect,
            })
        }
    }

    fn ensure(&mut self, width: i32, height: i32) -> Option<()> {
        if !self.bitmap.is_invalid() && self.size == (width, height) {
            return Some(());
        }
        unsafe {
            if self.memory.is_invalid() {
                self.memory = CreateCompatibleDC(None);
                if self.memory.is_invalid() {
                    return None;
                }
            }
            self.release_bitmap();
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
            let mut bits = std::ptr::null_mut();
            let bitmap =
                CreateDIBSection(Some(self.memory), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                    .ok()?;
            if bits.is_null() {
                let _ = DeleteObject(bitmap.into());
                return None;
            }
            let previous = SelectObject(self.memory, bitmap.into());
            if self.original.is_invalid() {
                self.original = previous;
            }
            self.bitmap = bitmap;
            self.bits = bits.cast();
            self.size = (width, height);
        }
        Some(())
    }

    unsafe fn release_bitmap(&mut self) {
        unsafe {
            if !self.bitmap.is_invalid() {
                if !self.memory.is_invalid() && !self.original.is_invalid() {
                    SelectObject(self.memory, self.original);
                }
                let _ = DeleteObject(self.bitmap.into());
            }
        }
        self.bitmap = HBITMAP::default();
        self.bits = std::ptr::null_mut();
        self.size = (0, 0);
    }
}

impl Drop for StripCapturer {
    fn drop(&mut self) {
        unsafe {
            self.release_bitmap();
            if !self.memory.is_invalid() {
                let _ = DeleteDC(self.memory);
            }
        }
    }
}

/// One card's BGRA pixels cut out of an already captured strip (no GDI calls). Empty when the
/// card does not fit inside the strip.
pub fn crop_from_strip(strip_pixels: &[u8], strip_rect: RECT, card_rect: RECT) -> Vec<u8> {
    let strip_width = strip_rect.right - strip_rect.left;
    let strip_height = strip_rect.bottom - strip_rect.top;
    let width = card_rect.right - card_rect.left;
    let height = card_rect.bottom - card_rect.top;
    let inside = width > 0
        && height > 0
        && card_rect.left >= strip_rect.left
        && card_rect.right <= strip_rect.right
        && card_rect.top >= strip_rect.top
        && card_rect.bottom <= strip_rect.bottom;
    if !inside || strip_pixels.len() < (strip_width * strip_height * 4) as usize {
        return Vec::new();
    }
    let mut crop = Vec::with_capacity((width * height * 4) as usize);
    for y in card_rect.top..card_rect.bottom {
        let start = (((y - strip_rect.top) * strip_width + (card_rect.left - strip_rect.left)) * 4)
            as usize;
        crop.extend_from_slice(&strip_pixels[start..start + (width * 4) as usize]);
    }
    crop
}

/// Integer luminance of a BGRA pixel.
fn luma(pixel: &[u8]) -> u32 {
    (pixel[2] as u32 * 54 + pixel[1] as u32 * 183 + pixel[0] as u32 * 19) >> 8
}

const DARK: u32 = 75;
const BRIGHT: u32 = 175;

/// Does this card slot look like a title: bright text pixels sitting inside a dark panel?
/// Deliberately lenient (a missed offer is far worse than a wasted OCR call).
fn slot_has_title(strip: &[u8], strip_rect: RECT, slot: RECT) -> bool {
    let stride = strip_rect.right - strip_rect.left;
    let (mut samples, mut dark, mut bright) = (0u32, 0u32, 0u32);
    for y in (slot.top..slot.bottom).step_by(3) {
        for x in (slot.left..slot.right).step_by(3) {
            let at = (((y - strip_rect.top) * stride + (x - strip_rect.left)) * 4) as usize;
            let Some(pixel) = strip.get(at..at + 4) else {
                return false;
            };
            let value = luma(pixel);
            samples += 1;
            dark += (value <= DARK) as u32;
            bright += (value >= BRIGHT) as u32;
        }
    }
    // Some text, a meaningful dark panel, and not a washed-out frame.
    samples > 0 && bright >= 4 && bright * 2 <= samples && dark * 10 >= samples
}

/// Fast pixel gate: is bright-on-dark title contrast present in at least two card slots of
/// either layout? Run before OCR so idle gameplay costs no OCR calls.
pub fn has_card_title_contrast(strip_pixels: &[u8], strip_rect: RECT, game: RECT) -> bool {
    CARD_COUNTS.into_iter().any(|count| {
        (0..count)
            .filter(|&index| {
                slot_has_title(strip_pixels, strip_rect, card_rect(game, count, index))
            })
            .count()
            >= 2
    })
}

/// FNV-1a over a grid of brightness buckets (dark / mid / bright), so hover glow and shimmer
/// do not change the hash but different text does.
fn bucket_hash(strip: &[u8], strip_rect: RECT, area: RECT, step: usize) -> u64 {
    let stride = strip_rect.right - strip_rect.left;
    let mut hash: u64 = 0xcbf29ce484222325;
    for y in (area.top..area.bottom).step_by(step) {
        for x in (area.left..area.right).step_by(step) {
            let at = (((y - strip_rect.top) * stride + (x - strip_rect.left)) * 4) as usize;
            let bucket = match strip.get(at..at + 4).map(luma) {
                Some(value) if value < 70 => 0u8,
                Some(value) if value > 165 => 2,
                Some(_) => 1,
                None => 3,
            };
            hash = (hash ^ bucket as u64).wrapping_mul(0x100000001b3);
        }
    }
    hash
}

/// Quantized 64-bit hash of one card's title crop inside the captured strip.
pub fn card_hash(strip_pixels: &[u8], strip_rect: RECT, card_rect: RECT) -> u64 {
    bucket_hash(strip_pixels, strip_rect, card_rect, 3)
}

fn card_hashes(strip: &StripView, game: RECT, count: usize) -> Vec<u64> {
    (0..count)
        .map(|index| card_hash(strip.pixels, strip.rect, card_rect(game, count, index)))
        .collect()
}

/// Coarse hash of the whole strip, to skip repeated OCR of an unchanged idle frame.
fn strip_hash(strip_pixels: &[u8], strip_rect: RECT) -> u64 {
    bucket_hash(strip_pixels, strip_rect, strip_rect, 8)
}

/// One card's title crop and what OCR read from it, kept so failed reads can be saved.
#[derive(Clone, Default)]
pub struct Sample {
    pixels: Vec<u8>,
    width: i32,
    height: i32,
    lines: Vec<String>,
    matched: bool,
}

impl Sample {
    /// Did OCR read a known augment from this card?
    #[cfg(test)]
    pub fn is_matched(&self) -> bool {
        self.matched
    }
}

/// True when any card failed to match, so the samples are worth saving.
pub fn any_miss(samples: &[Sample]) -> bool {
    samples.iter().any(|sample| !sample.matched)
}

/// One card read for [`ocr_crops_parallel`]: the caller's tag and what OCR made of it.
pub type CardRead = (usize, Option<CardStats>, Sample);

/// Reads every `(tag, BGRA pixels, width, height)` crop. Each crop uses its own `OcrEngine`
/// instance from `engines` so Windows OCR runs concurrently without `0x80004004` ("Another
/// RecognizeAsync operation is already running!").
pub fn ocr_crops_parallel(
    engines: &[OcrEngine],
    tiers: &Tiers,
    crops: Vec<(usize, Vec<u8>, i32, i32)>,
) -> Result<Vec<CardRead>> {
    if engines.is_empty() || crops.is_empty() {
        return Ok(Vec::new());
    }
    let mut reads = Vec::with_capacity(crops.len());
    let mut iter = crops.into_iter();
    loop {
        let mut pending = Vec::new();
        for engine in engines {
            let Some((tag, pixels, width, height)) = iter.next() else {
                break;
            };
            let writer = DataWriter::new()?;
            writer.WriteBytes(&pixels)?;
            let buffer = writer.DetachBuffer()?;
            let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
                &buffer,
                BitmapPixelFormat::Bgra8,
                width,
                height,
                BitmapAlphaMode::Ignore,
            )?;
            let operation = engine.RecognizeAsync(&bitmap)?;
            pending.push((tag, pixels, width, height, operation));
        }
        if pending.is_empty() {
            break;
        }
        for (tag, pixels, width, height, operation) in pending {
            let result = operation.join()?;
            let mut lines = Vec::new();
            for line in result.Lines()? {
                lines.push(line.Text()?.to_string_lossy());
            }
            let stats = best_title(tiers, &lines);
            reads.push((
                tag,
                stats,
                Sample {
                    pixels,
                    width,
                    height,
                    lines,
                    matched: stats.is_some(),
                },
            ));
        }
    }
    Ok(reads)
}

/// Reads the given card slots of a `count`-card layout from an already captured strip.
fn ocr_cards(
    engines: &[OcrEngine],
    tiers: &Tiers,
    strip: &StripView,
    game: RECT,
    count: usize,
    indices: &[usize],
) -> Result<Vec<CardRead>> {
    let crops = indices
        .iter()
        .filter_map(|&index| {
            let rect = card_rect(game, count, index);
            let pixels = crop_from_strip(strip.pixels, strip.rect, rect);
            (!pixels.is_empty()).then_some((
                index,
                pixels,
                rect.right - rect.left,
                rect.bottom - rect.top,
            ))
        })
        .collect();
    ocr_crops_parallel(engines, tiers, crops)
}

/// What the probe card (index 1) of each layout read, in `CARD_COUNTS` order. A wrong layout's
/// crop straddles two titles and reads nothing.
fn probe_layouts(
    engines: &[OcrEngine],
    tiers: &Tiers,
    strip: &StripView,
    game: RECT,
) -> Result<Vec<(usize, Option<CardStats>, Sample)>> {
    let crops = CARD_COUNTS
        .into_iter()
        .filter_map(|count| {
            let rect = card_rect(game, count, 1);
            let pixels = crop_from_strip(strip.pixels, strip.rect, rect);
            (!pixels.is_empty()).then_some((
                count,
                pixels,
                rect.right - rect.left,
                rect.bottom - rect.top,
            ))
        })
        .collect();
    let mut reads = ocr_crops_parallel(engines, tiers, crops)?;
    reads.sort_by_key(|read| read.0);
    Ok(reads)
}

type Cards = (Vec<Option<CardStats>>, Vec<Sample>);

/// Reads a whole `count`-card offer, reusing the already read probe card (index 1).
fn read_offer(
    engines: &[OcrEngine],
    tiers: &Tiers,
    strip: &StripView,
    game: RECT,
    count: usize,
    probe: (Option<CardStats>, Sample),
) -> Result<Cards> {
    let rest: Vec<usize> = (0..count).filter(|&index| index != 1).collect();
    let mut cards = vec![None; count];
    let mut samples = vec![Sample::default(); count];
    (cards[1], samples[1]) = probe;
    for (index, stats, sample) in ocr_cards(engines, tiers, strip, game, count, &rest)? {
        cards[index] = stats;
        samples[index] = sample;
    }
    Ok((cards, samples))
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

/// How many polls an unchanged idle frame that looks like an offer is skipped before OCR is
/// retried anyway (covers an offer whose first read missed and then never changes).
const IDLE_RECHECK_POLLS: u8 = 4;

/// Consecutive unreadable polls before an open offer is considered closed.
const CLOSE_AFTER_EMPTY: u8 = 2;

/// Minimum recognized cards required before an automatic offer opens (prevents 1-card false
/// positives from the Shop or Tab Scoreboard).
const MIN_AUTO_CARDS: usize = 2;

/// Consecutive pixel-gate passes with zero valid offer before flagging a possible missed layout.
const GATE_MISS_THRESHOLD: u8 = 6;

/// What a [`Scanner::poll_offer`] call found.
pub enum OfferEvent {
    /// No OCR ran: no offer is open, or the open offer's card pixels haven't changed.
    Unchanged,
    /// A new offer opened, or one or more cards changed (only those were re-OCR'd).
    Updated {
        count: usize,
        cards: Vec<Option<CardStats>>,
        samples: Vec<Sample>,
        any_miss: bool,
    },
    /// The open offer went away.
    Closed,
    /// Pixel gate fired repeatedly without reading an offer — worth a rate-limited diag snapshot.
    GateNoMatch {
        strip_pixels: Vec<u8>,
        strip_rect: RECT,
    },
}

/// Stateful offer tracker for the polling loop: one `BitBlt` per poll, OCR only when needed.
pub struct Scanner {
    engines: Vec<OcrEngine>,
    capturer: StripCapturer,
    active_count: Option<usize>,
    card_hashes: Vec<u64>,
    cards: Vec<Option<CardStats>>,
    samples: Vec<Sample>,
    last_idle_hash: u64,
    empty_streak: u8,
    idle_skips: u8,
    gate_miss_streak: u8,
}

impl Scanner {
    pub fn new(engines: Vec<OcrEngine>) -> Self {
        Self {
            engines,
            capturer: StripCapturer::new(),
            active_count: None,
            card_hashes: Vec::new(),
            cards: Vec::new(),
            samples: Vec::new(),
            last_idle_hash: 0,
            empty_streak: 0,
            idle_skips: 0,
            gate_miss_streak: 0,
        }
    }

    /// Forgets the open offer so the next poll starts from scratch.
    pub fn reset(&mut self) {
        self.active_count = None;
        self.card_hashes.clear();
        self.cards.clear();
        self.samples.clear();
        self.empty_streak = 0;
        self.idle_skips = 0;
        self.last_idle_hash = 0;
        self.gate_miss_streak = 0;
    }

    pub fn poll_offer(&mut self, tiers: &Tiers, game: RECT) -> Result<OfferEvent> {
        let Some(strip) = self.capturer.capture_strip(game) else {
            return Ok(OfferEvent::Unchanged);
        };
        match self.active_count {
            Some(count) => {
                let hashes = card_hashes(&strip, game, count);
                let changed: Vec<usize> = (0..count)
                    .filter(|&index| self.card_hashes.get(index) != Some(&hashes[index]))
                    .collect();
                if changed.is_empty() {
                    return Ok(OfferEvent::Unchanged);
                }
                if !has_card_title_contrast(strip.pixels, strip.rect, game) {
                    self.reset();
                    return Ok(OfferEvent::Closed);
                }
                let mut cards = self.cards.clone();
                let mut samples = self.samples.clone();
                for (index, stats, sample) in
                    ocr_cards(&self.engines, tiers, &strip, game, count, &changed)?
                {
                    cards[index] = stats;
                    samples[index] = sample;
                }
                if cards.iter().all(Option::is_none) {
                    self.empty_streak += 1;
                    if self.empty_streak >= CLOSE_AFTER_EMPTY {
                        self.reset();
                        return Ok(OfferEvent::Closed);
                    }
                    // Keep the old state (and hashes) so the next poll re-reads the same cards.
                    return Ok(OfferEvent::Unchanged);
                }
                self.empty_streak = 0;
                self.card_hashes = hashes;
                if cards == self.cards {
                    return Ok(OfferEvent::Unchanged);
                }
                self.cards = cards;
                self.samples = samples;
                Ok(self.updated(count))
            }
            None => {
                if !has_card_title_contrast(strip.pixels, strip.rect, game) {
                    self.idle_skips = 0;
                    self.gate_miss_streak = 0;
                    return Ok(OfferEvent::Unchanged);
                }
                let hash = strip_hash(strip.pixels, strip.rect);
                if hash == self.last_idle_hash && self.idle_skips < IDLE_RECHECK_POLLS {
                    self.idle_skips += 1;
                    return Ok(OfferEvent::Unchanged);
                }
                self.last_idle_hash = hash;
                self.idle_skips = 0;
                let probe_hit = probe_layouts(&self.engines, tiers, &strip, game)?
                    .into_iter()
                    .find(|(_, stats, _)| stats.is_some())
                    .map(|(count, stats, sample)| (count, (stats, sample)));
                if let Some((count, probe)) = probe_hit {
                    let (cards, samples) =
                        read_offer(&self.engines, tiers, &strip, game, count, probe)?;
                    if cards.iter().flatten().count() >= MIN_AUTO_CARDS {
                        let hashes = card_hashes(&strip, game, count);
                        self.gate_miss_streak = 0;
                        self.open(hashes, count, cards, samples);
                        return Ok(self.updated(count));
                    }
                }
                self.gate_miss_streak = self.gate_miss_streak.saturating_add(1);
                if self.gate_miss_streak == GATE_MISS_THRESHOLD {
                    return Ok(OfferEvent::GateNoMatch {
                        strip_pixels: strip.pixels.to_vec(),
                        strip_rect: strip.rect,
                    });
                }
                Ok(OfferEvent::Unchanged)
            }
        }
    }

    /// Manual scan (F8): guess the layout from the probe card (default three cards), read every
    /// card, and adopt the result as the open offer when anything was recognized.
    pub fn force_scan(&mut self, tiers: &Tiers, game: RECT) -> Result<Scan> {
        let Some(strip) = self.capturer.capture_strip(game) else {
            return Ok((3, vec![None; 3], vec![Sample::default(); 3]));
        };
        let mut probes = probe_layouts(&self.engines, tiers, &strip, game)?;
        let chosen = probes
            .iter()
            .position(|(_, stats, _)| stats.is_some())
            .or_else(|| probes.iter().position(|(count, _, _)| *count == 3));
        let (count, probe) = match chosen {
            Some(position) => {
                let (count, stats, sample) = probes.swap_remove(position);
                (count, (stats, sample))
            }
            None => (3, (None, Sample::default())),
        };
        let (cards, samples) = read_offer(&self.engines, tiers, &strip, game, count, probe)?;
        if cards.iter().any(Option::is_some) {
            let hashes = card_hashes(&strip, game, count);
            self.open(hashes, count, cards.clone(), samples.clone());
        }
        Ok((count, cards, samples))
    }

    fn open(
        &mut self,
        hashes: Vec<u64>,
        count: usize,
        cards: Vec<Option<CardStats>>,
        samples: Vec<Sample>,
    ) {
        self.card_hashes = hashes;
        self.active_count = Some(count);
        self.cards = cards;
        self.samples = samples;
        self.empty_streak = 0;
    }

    fn updated(&self, count: usize) -> OfferEvent {
        OfferEvent::Updated {
            count,
            cards: self.cards.clone(),
            samples: self.samples.clone(),
            any_miss: any_miss(&self.samples),
        }
    }
}

/// A full read: card count, per-card stats, per-card samples.
pub type Scan = (usize, Vec<Option<CardStats>>, Vec<Sample>);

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

#[cfg(test)]
mod tests {
    use super::*;

    const GAME: RECT = RECT {
        left: 100,
        top: 50,
        right: 3940,
        bottom: 1490,
    };

    fn fill(strip: &mut [u8], strip_rect: RECT, area: RECT, value: u8) {
        let stride = strip_rect.right - strip_rect.left;
        for y in area.top..area.bottom {
            for x in area.left..area.right {
                let at = (((y - strip_rect.top) * stride + (x - strip_rect.left)) * 4) as usize;
                strip[at..at + 4].copy_from_slice(&[value, value, value, 255]);
            }
        }
    }

    /// A strip of flat `background` with dark panels and bright title text bars on `slots`.
    fn synthetic_strip(background: u8, count: usize, slots: &[usize], text_row: i32) -> Vec<u8> {
        let rect = strip_rect(GAME).unwrap();
        let mut strip = vec![0; ((rect.right - rect.left) * (rect.bottom - rect.top) * 4) as usize];
        fill(&mut strip, rect, rect, background);
        for &slot in slots {
            let card = card_rect(GAME, count, slot);
            fill(&mut strip, rect, card, 30);
            // Two bright "text" bars across the title.
            for bar in 0..2 {
                let top = card.top + 90 + text_row + bar * 40;
                let text = RECT {
                    left: card.left + 60,
                    right: card.right - 60,
                    top,
                    bottom: top + 14,
                };
                fill(&mut strip, rect, text, 240);
            }
        }
        strip
    }

    #[test]
    fn matches_measured_card_centres() {
        // Live 3840x1440 offers: three cards at 1430/1920/2410, four at 1184/1674/2164/2654.
        assert_eq!(card_centers(3840, 1440, 3), [1431, 1920, 2409]);
        assert_eq!(card_centers(3840, 1440, 4), [1187, 1676, 2164, 2653]);
        // Cursor hit-testing maps clicks on cards to slots and ignores clicks outside cards.
        let game = RECT {
            left: 640,
            top: 0,
            right: 640 + 3840,
            bottom: 1440,
        };
        assert_eq!(card_slot_at(game, 3, 640 + 1431, 600), Some(0));
        assert_eq!(card_slot_at(game, 3, 640 + 1920, 600), Some(1));
        assert_eq!(card_slot_at(game, 3, 640 + 2409, 600), Some(2));
        assert_eq!(card_slot_at(game, 3, 640 + 1920, 50), None);
        assert_eq!(card_slot_at(game, 3, 640 + 50, 600), None);
    }

    #[test]
    fn strip_covers_every_card_of_both_layouts() {
        let strip = strip_rect(GAME).unwrap();
        for count in CARD_COUNTS {
            for index in 0..count {
                let card = card_rect(GAME, count, index);
                assert!(card.left >= strip.left && card.right <= strip.right);
                assert!(card.top >= strip.top && card.bottom <= strip.bottom);
            }
        }
        let outer = [card_rect(GAME, 4, 0), card_rect(GAME, 4, 3)];
        assert_eq!(strip.left, outer[0].left);
        assert_eq!(strip.right, outer[1].right);
        assert_eq!(strip.top, GAME.top + 1440 * 33 / 100);
        assert_eq!(strip.bottom - strip.top, 1440 * 19 / 100);
        assert!(strip_rect(RECT::default()).is_none());
    }

    #[test]
    fn crops_cards_out_of_the_strip_exactly() {
        let rect = strip_rect(GAME).unwrap();
        let width = rect.right - rect.left;
        // Encode each pixel's screen coordinates into its colour.
        let mut strip = Vec::new();
        for y in rect.top..rect.bottom {
            for x in rect.left..rect.right {
                strip.extend_from_slice(&[x as u8, y as u8, ((x >> 8) ^ (y >> 8)) as u8, 255]);
            }
        }
        assert_eq!(strip.len(), (width * (rect.bottom - rect.top) * 4) as usize);
        let card = card_rect(GAME, 3, 2);
        let crop = crop_from_strip(&strip, rect, card);
        let crop_width = card.right - card.left;
        assert_eq!(
            crop.len(),
            (crop_width * (card.bottom - card.top) * 4) as usize
        );
        for (row, y) in (card.top..card.bottom).enumerate() {
            for (column, x) in (card.left..card.right).enumerate() {
                let at = (row * crop_width as usize + column) * 4;
                assert_eq!(
                    crop[at..at + 4],
                    [x as u8, y as u8, ((x >> 8) ^ (y >> 8)) as u8, 255]
                );
            }
        }
        // A card outside the strip yields nothing.
        let outside = RECT {
            top: rect.top - 5,
            ..card
        };
        assert!(crop_from_strip(&strip, rect, outside).is_empty());
    }

    #[test]
    fn gate_passes_card_titles_and_rejects_idle_frames() {
        let rect = strip_rect(GAME).unwrap();
        for count in CARD_COUNTS {
            let all: Vec<usize> = (0..count).collect();
            let offer = synthetic_strip(120, count, &all, 0);
            assert!(has_card_title_contrast(&offer, rect, GAME), "{count} cards");
        }
        // Two of three cards is enough (e.g. one mid-reroll).
        let partial = synthetic_strip(120, 3, &[0, 2], 0);
        assert!(has_card_title_contrast(&partial, rect, GAME));
        // Flat grey, flat bright and black frames are not offers (dark panels without any
        // title text are not either).
        for flat in [0u8, 120, 255] {
            let strip = synthetic_strip(flat, 3, &[], 0);
            assert!(!has_card_title_contrast(&strip, rect, GAME), "flat {flat}");
        }
        let mut panels = synthetic_strip(120, 3, &[], 0);
        for index in 0..3 {
            fill(&mut panels, rect, card_rect(GAME, 3, index), 30);
        }
        assert!(!has_card_title_contrast(&panels, rect, GAME));
        let empty = vec![0; offer_len(rect)];
        assert!(!has_card_title_contrast(&empty, rect, GAME));
        assert!(!has_card_title_contrast(&[], rect, GAME));
    }

    fn offer_len(rect: RECT) -> usize {
        ((rect.right - rect.left) * (rect.bottom - rect.top) * 4) as usize
    }

    #[test]
    fn card_hash_ignores_jitter_but_sees_new_text() {
        let rect = strip_rect(GAME).unwrap();
        let card = card_rect(GAME, 3, 1);
        let base = synthetic_strip(120, 3, &[0, 1, 2], 0);
        let hash = card_hash(&base, rect, card);
        // Hover glow / shimmer: +-6 brightness noise on every channel.
        let mut seed = 12345u32;
        let jittered: Vec<u8> = base
            .iter()
            .enumerate()
            .map(|(at, &value)| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                if at % 4 == 3 {
                    value
                } else {
                    (value as i32 + (seed >> 24) as i32 % 13 - 6) as u8
                }
            })
            .collect();
        assert_eq!(card_hash(&jittered, rect, card), hash);
        // A different title (text bars elsewhere) changes this card but not its neighbours.
        let rerolled = synthetic_strip(120, 3, &[0, 1, 2], 25);
        assert_ne!(card_hash(&rerolled, rect, card), hash);
        // A closed offer changes it too.
        let closed = synthetic_strip(120, 3, &[], 0);
        assert_ne!(card_hash(&closed, rect, card), hash);
        // Cards with identical text are independent of position.
        let first = card_hash(&base, rect, card_rect(GAME, 3, 0));
        let third = card_hash(&base, rect, card_rect(GAME, 3, 2));
        assert_eq!(first, third);
    }

    #[test]
    fn capturer_reuses_its_buffer_and_resizes() {
        // Needs a desktop session; skip quietly where capture is unavailable.
        let mut capturer = StripCapturer::new();
        let first = RECT {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 720,
        };
        let Some(view) = capturer.capture_strip(first) else {
            return;
        };
        let (pointer, rect) = (view.pixels.as_ptr(), view.rect);
        assert_eq!(view.pixels.len(), offer_len(rect));
        let again = capturer.capture_strip(first).unwrap();
        assert_eq!(again.pixels.as_ptr(), pointer);
        let bigger = RECT {
            right: 1920,
            bottom: 1080,
            ..first
        };
        let resized = capturer.capture_strip(bigger).unwrap();
        assert_eq!(resized.pixels.len(), offer_len(resized.rect));
    }

    #[test]
    fn parallel_ocr_pool_runs_concurrent_crops_without_collision() {
        unsafe {
            let _ = windows::Win32::System::WinRT::RoInitialize(
                windows::Win32::System::WinRT::RO_INIT_MULTITHREADED,
            );
        }
        let Ok(engines) = english_ocr_pool(4) else {
            return;
        };
        let data = crate::tiers::Dataset::load();
        let tiers = data.tiers();
        // Run 4 concurrent crops (including more than 1 engine) to catch 0x80004004 collisions.
        let crops: Vec<_> = (0..4)
            .map(|i| (i, vec![30u8; 64 * 32 * 4], 64, 32))
            .collect();
        let reads = ocr_crops_parallel(&engines, &tiers, crops)
            .expect("independent OcrEngine pool must run RecognizeAsync concurrently");
        assert_eq!(reads.len(), 4);
    }

    #[test]
    fn miss_helpers_follow_samples() {
        let matched = Sample {
            matched: true,
            ..Sample::default()
        };
        assert!(matched.is_matched());
        assert!(!any_miss(std::slice::from_ref(&matched)));
        assert!(any_miss(&[matched, Sample::default()]));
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
