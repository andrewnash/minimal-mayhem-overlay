use windows::{
    Globalization::Language,
    Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
    Win32::{Foundation::*, Graphics::Gdi::*},
    core::{HSTRING, Result},
};

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    slice,
    time::{Duration, Instant},
};

use crate::{
    anvils::{self, AnvilCard},
    augment_icons,
    dxgi::{DxgiCapture, DxgiCapturer},
    tiers::{CardStats, Tiers},
};

/// A recognized offer card: either an ARAM Mayhem Augment or a Stat Anvil shard.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CardChoice {
    Augment(CardStats),
    Anvil(AnvilCard),
}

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

/// Screen rectangle of one card's augment icon (centered above the title at 28.5% of game height,
/// sized to 43% of card spacing — measured on live 1440p captures and `augment-overlay.png`).
pub fn icon_rect(game: RECT, count: usize, index: usize) -> RECT {
    let width = game.right - game.left;
    let height = game.bottom - game.top;
    let centers = card_centers(width, height, count);
    let spacing = (height * 34 / 100).min(width / 4);
    let size = (spacing * 43 / 100).max(16);
    let center_x = game.left + centers[index];
    let center_y = game.top + height * 285 / 1000;
    let left = center_x - size / 2;
    let top = center_y - size / 2;
    RECT {
        left,
        top,
        right: left + size,
        bottom: top + size,
    }
}

/// Horizontal strip covering every icon and title crop of both layouts, so one capture serves all cards.
pub fn strip_rect(game: RECT) -> Option<RECT> {
    if game.right - game.left < 8 || game.bottom - game.top < 8 {
        return None;
    }
    let widest = *CARD_COUNTS.last()?;
    let first = card_rect(game, widest, 0);
    let last = card_rect(game, widest, widest - 1);
    let first_icon = icon_rect(game, widest, 0);
    let last_icon = icon_rect(game, widest, widest - 1);
    let icon_pad = ((first_icon.bottom - first_icon.top) / 16).max(2);
    let rect = RECT {
        left: first.left.min(first_icon.left).max(game.left),
        top: (first_icon.top - icon_pad).min(first.top).max(game.top),
        right: last.right.max(last_icon.right).min(game.right),
        bottom: first
            .bottom
            .max(first_icon.bottom + icon_pad)
            .min(game.bottom),
    };
    (rect.right > rect.left && rect.bottom > rect.top).then_some(rect)
}

/// BGRA pixels of the captured strip, valid until the next capture.
pub struct StripView<'a> {
    pub pixels: &'a [u8],
    pub rect: RECT,
}

/// Result of a fast strip capture (DXGI Desktop Duplication with GDI `BitBlt` fallback).
pub enum CaptureFrame<'a> {
    /// Fresh pixels for the strip (from DXGI GPU copy or GDI fallback).
    Fresh(StripView<'a>),
    /// DXGI confirmed no desktop pixels inside the strip changed since the previous capture.
    Unchanged,
    /// Capture could not be performed for this rectangle.
    Unavailable,
}

/// How long to wait before retrying DXGI initialization if it is unavailable (e.g. RDP/headless).
const DXGI_RETRY_GAP: Duration = Duration::from_secs(5);

/// Reusable capture backend: prefers GPU-backed DXGI Desktop Duplication (zero DWM stall, dirty
/// rect skipping) and transparently falls back to a reusable GDI DIB `BitBlt`.
pub struct StripCapturer {
    dxgi: Option<DxgiCapturer>,
    dxgi_retry_at: Option<Instant>,
    dxgi_logged: bool,
    memory: HDC,
    bitmap: HBITMAP,
    original: HGDIOBJ,
    bits: *mut u8,
    size: (i32, i32),
}

// GDI and DXGI handles may move between threads as long as one thread uses them at a time, which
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
            dxgi: None,
            dxgi_retry_at: None,
            dxgi_logged: false,
            memory: HDC::default(),
            bitmap: HBITMAP::default(),
            original: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
            size: (0, 0),
        }
    }

    /// Releases DXGI D3D11 and GDI DIB resources when League loses focus to keep idle RAM minimal.
    pub fn release_resources(&mut self) {
        self.dxgi = None;
        self.dxgi_retry_at = None;
        unsafe {
            self.release_bitmap();
        }
    }

    /// Fast capture for the live polling loop: uses DXGI Desktop Duplication when available. When
    /// `use_probe` is true (no offer currently open), reads only a thin 12-row probe ribbon (~100 KB)
    /// and skips the full ~3.8 MB strip copy unless at least two card slots look dark.
    pub fn capture_fast(
        &mut self,
        game: RECT,
        allow_unchanged: bool,
        use_probe: bool,
    ) -> CaptureFrame<'_> {
        let Some(rect) = strip_rect(game) else {
            return CaptureFrame::Unavailable;
        };
        if self.dxgi.as_ref().is_some_and(|d| !d.contains(rect)) {
            self.dxgi = None;
        }
        if self.dxgi.is_none() && self.dxgi_retry_at.is_none_or(|at| Instant::now() >= at) {
            match DxgiCapturer::open_for(rect) {
                Some(dxgi) => {
                    if !self.dxgi_logged {
                        println!("Screen capture: DXGI Desktop Duplication active.");
                        self.dxgi_logged = true;
                    }
                    self.dxgi = Some(dxgi);
                    self.dxgi_retry_at = None;
                }
                None => {
                    self.dxgi_retry_at = Some(Instant::now() + DXGI_RETRY_GAP);
                }
            }
        }
        enum DxgiStep {
            Fresh,
            Unchanged,
            Cached,
            FallbackGdi,
        }
        let step = if let Some(dxgi) = self.dxgi.as_mut() {
            let probe_arg = use_probe.then(|| {
                let pr = probe_ribbon_rect(game, rect);
                (pr, move |pixels: &[u8], _pw: i32, _ph: i32| {
                    probe_has_dark_panels(pixels, pr, game)
                })
            });
            match dxgi.capture_with_probe(rect, probe_arg) {
                Ok(DxgiCapture::Fresh) => DxgiStep::Fresh,
                Ok(DxgiCapture::Unchanged) => {
                    if allow_unchanged {
                        DxgiStep::Unchanged
                    } else if dxgi.cached(rect).is_some() {
                        DxgiStep::Cached
                    } else {
                        DxgiStep::FallbackGdi
                    }
                }
                Ok(DxgiCapture::NeedInitialFrame) => DxgiStep::FallbackGdi,
                Err(()) => {
                    self.dxgi = None;
                    self.dxgi_retry_at = Some(Instant::now() + DXGI_RETRY_GAP);
                    DxgiStep::FallbackGdi
                }
            }
        } else {
            DxgiStep::FallbackGdi
        };
        match step {
            DxgiStep::Fresh | DxgiStep::Cached => {
                let pixels = self
                    .dxgi
                    .as_ref()
                    .and_then(|dxgi| dxgi.cached(rect))
                    .unwrap_or(&[]);
                CaptureFrame::Fresh(StripView { pixels, rect })
            }
            DxgiStep::Unchanged => CaptureFrame::Unchanged,
            DxgiStep::FallbackGdi => match self.capture_strip(game) {
                Some(view) => CaptureFrame::Fresh(view),
                None => CaptureFrame::Unavailable,
            },
        }
    }

    /// One GDI `BitBlt` of the strip into the reused buffer.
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

/// Thin 12-row horizontal ribbon cutting through the dark interior of augment/anvil cards
/// (~99 KB on 3840x1440 vs ~3.8 MB for the full strip — 38x less GPU readback while idle).
fn probe_ribbon_rect(game: RECT, strip: RECT) -> RECT {
    let height = game.bottom - game.top;
    let top = (game.top + height * 43 / 100)
        .max(strip.top)
        .min((strip.bottom - 12).max(strip.top));
    let bottom = (top + 12).min(strip.bottom);
    RECT {
        left: strip.left,
        top,
        right: strip.right,
        bottom,
    }
}

/// Fast dark-panel check on the 12-row probe ribbon: true when at least two card slots of either
/// layout have >= 45% dark pixels (`luma <= 75`), indicating card panels may be on screen.
fn probe_has_dark_panels(pixels: &[u8], probe: RECT, game: RECT) -> bool {
    let stride = probe.right - probe.left;
    let rows = probe.bottom - probe.top;
    if stride <= 0 || rows <= 0 || pixels.len() < (stride * rows * 4) as usize {
        return true;
    }
    CARD_COUNTS.into_iter().any(|count| {
        (0..count)
            .filter(|&index| {
                let slot = card_rect(game, count, index);
                let x0 = (slot.left - probe.left).clamp(0, stride);
                let x1 = (slot.right - probe.left).clamp(0, stride);
                let (mut samples, mut dark) = (0u32, 0u32);
                for y in (0..rows).step_by(3) {
                    let row = (y * stride) as usize;
                    for x in (x0..x1).step_by(6) {
                        let at = (row + x as usize) * 4;
                        if let Some(px) = pixels.get(at..at + 4) {
                            samples += 1;
                            dark += (luma(px) <= DARK) as u32;
                        }
                    }
                }
                samples > 0 && dark * 20 >= samples * 9
            })
            .count()
            >= 2
    })
}

/// Shimmer-proof 8x8 coarse ternary signature of a card's title region. Hover glow nudges at most
/// 1-3 cells; a real reroll or offer close flips 15-45 cells.
type CardSig = [u8; 64];
const SIG_CHANGE_THRESHOLD: usize = 6;

fn card_signature(strip_pixels: &[u8], strip_rect: RECT, card: RECT) -> CardSig {
    let stride = strip_rect.right - strip_rect.left;
    let w = (card.right - card.left).max(1);
    // Focus on the upper 60% of the title crop (the title + tag, avoiding animated body/bottom glow).
    let h = ((card.bottom - card.top) * 60 / 100).max(1);
    let mut sig = [1u8; 64];
    for gy in 0..8i32 {
        let y = card.top + (gy * 2 + 1) * h / 16;
        for gx in 0..8i32 {
            let x = card.left + (gx * 2 + 1) * w / 16;
            let at = (((y - strip_rect.top) * stride + (x - strip_rect.left)) * 4) as usize;
            sig[(gy * 8 + gx) as usize] = match strip_pixels.get(at..at + 4).map(luma) {
                Some(v) if v < 55 => 0,
                Some(v) if v > 185 => 2,
                _ => 1,
            };
        }
    }
    sig
}

fn card_signatures(strip: &StripView, game: RECT, count: usize) -> Vec<CardSig> {
    (0..count)
        .map(|index| card_signature(strip.pixels, strip.rect, card_rect(game, count, index)))
        .collect()
}

fn sig_changed(a: &CardSig, b: &CardSig) -> bool {
    a.iter().zip(b.iter()).filter(|(x, y)| x != y).count() >= SIG_CHANGE_THRESHOLD
}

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
    // Some text, a solid dark card interior (>= 50% dark pixels), and not a washed-out frame.
    samples > 0 && bright >= 4 && bright * 2 <= samples && dark * 2 >= samples
}

/// Fast pixel gate: is bright-on-dark title contrast present in at least two card slots of
/// either layout? Run before OCR so idle gameplay costs no OCR calls.
pub fn has_card_title_contrast(strip_pixels: &[u8], strip_rect: RECT, game: RECT) -> bool {
    preferred_layout(strip_pixels, strip_rect, game).is_some()
}

/// Center 30% horizontal core of a card slot: disjoint between 3-card and 4-card layouts so
/// `preferred_layout` tells 3-card vs 4-card offers apart cleanly in <0.05 ms without OCR.
fn slot_core(slot: RECT) -> RECT {
    let inset = (slot.right - slot.left) * 35 / 100;
    RECT {
        left: slot.left + inset,
        right: slot.right - inset,
        ..slot
    }
}

/// Picks the most likely card layout (3 or 4) from pixel contrast alone (<0.05 ms), so a new
/// offer can OCR all cards in one single parallel batch instead of probing first.
pub fn preferred_layout(strip_pixels: &[u8], strip_rect: RECT, game: RECT) -> Option<usize> {
    let full_hits = |count: usize| {
        (0..count)
            .filter(|&index| {
                slot_has_title(strip_pixels, strip_rect, card_rect(game, count, index))
            })
            .count()
    };
    let hits_3 = full_hits(3);
    let hits_4 = full_hits(4);
    if hits_3 < 2 && hits_4 < 2 {
        return None;
    }
    let core_hits = |count: usize| {
        (0..count)
            .filter(|&index| {
                slot_has_title(
                    strip_pixels,
                    strip_rect,
                    slot_core(card_rect(game, count, index)),
                )
            })
            .count()
    };
    let core_3 = core_hits(3);
    let core_4 = core_hits(4);
    if core_3 != core_4 {
        return Some(if core_4 > core_3 { 4 } else { 3 });
    }
    // 3-card offers are the common case; prefer 3 unless 4 clearly has more contrasting slots.
    Some(if hits_4 > hits_3 && hits_3 < 2 { 4 } else { 3 })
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
    score: f64,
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
pub type CardRead = (usize, Option<CardChoice>, Sample);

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
            let (choice, score) = match best_title_scored(tiers, &lines) {
                Some((stats, score)) => (Some(CardChoice::Augment(stats)), score),
                None => match anvils::recognize_lines(&lines) {
                    Some((anvil, score)) => (Some(CardChoice::Anvil(anvil)), score),
                    None => (None, 0.0),
                },
            };
            reads.push((
                tag,
                choice,
                Sample {
                    pixels,
                    width,
                    height,
                    lines,
                    matched: choice.is_some(),
                    score,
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

/// Self-learning persistent map from `(game_width, game_height, card_hash)` to stable `augment_id`.
/// After an augment title is OCR'd cleanly once, future appearances match in <0.01 ms with zero OCR.
const MAX_CACHE_ENTRIES: usize = 2000;
const CACHE_MIN_SCORE: f64 = 0.88;

pub struct TitleCache {
    path: Option<PathBuf>,
    entries: HashMap<(i32, i32, u64), String>,
    dirty: bool,
}

impl TitleCache {
    pub fn load(path: Option<PathBuf>) -> Self {
        let mut entries = HashMap::new();
        if let Some(ref file) = path
            && let Ok(text) = fs::read_to_string(file)
        {
            for line in text.lines() {
                let mut parts = line.split('\t');
                if let (Some(w), Some(h), Some(hash), Some(id)) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                    && let (Ok(w), Ok(h), Ok(hash)) = (
                        w.parse::<i32>(),
                        h.parse::<i32>(),
                        u64::from_str_radix(hash, 16),
                    )
                    && !id.is_empty()
                {
                    entries.insert((w, h, hash), id.to_string());
                }
            }
        }
        Self {
            path,
            entries,
            dirty: false,
        }
    }

    pub fn lookup(&self, game: RECT, hash: u64, tiers: &Tiers) -> Option<CardStats> {
        let key = (game.right - game.left, game.bottom - game.top, hash);
        let id = self.entries.get(&key)?;
        tiers.by_id(id)
    }

    pub fn remember(&mut self, game: RECT, hash: u64, id: &str) {
        if id.is_empty() {
            return;
        }
        let key = (game.right - game.left, game.bottom - game.top, hash);
        if self.entries.get(&key).map(String::as_str) == Some(id) {
            return;
        }
        if self.entries.len() >= MAX_CACHE_ENTRIES && !self.entries.contains_key(&key) {
            // Keep bounded; drop oldest/arbitrary quarter if somehow saturated.
            let drop_count = MAX_CACHE_ENTRIES / 4;
            let doomed: Vec<_> = self.entries.keys().take(drop_count).copied().collect();
            for k in doomed {
                self.entries.remove(&k);
            }
        }
        self.entries.insert(key, id.to_string());
        self.dirty = true;
    }

    /// Writes the cache asynchronously off the scanner thread when new entries were learned.
    pub fn flush_async(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        let Some(path) = self.path.clone() else {
            return;
        };
        let mut out = String::with_capacity(self.entries.len() * 40);
        for ((w, h, hash), id) in &self.entries {
            use std::fmt::Write;
            let _ = writeln!(out, "{w}\t{h}\t{hash:016x}\t{id}");
        }
        let _ = std::thread::Builder::new()
            .name("overlay-cache".into())
            .spawn(move || {
                if let Some(parent) = path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let tmp = path.with_extension("tsv.tmp");
                if fs::write(&tmp, out.as_bytes()).is_ok() {
                    let _ = fs::rename(&tmp, &path);
                }
            });
    }
}

/// Reads slots of a `count`-card layout using our 3-tier recognition pipeline:
/// 1) `TitleCache` hash hit (~0.005 ms),
/// 2) pure-Rust augment icon ZNCC template match (~0.05 ms),
/// 3) single-engine Windows OCR fallback (loaded lazily on first miss) only for uncached cards.
#[allow(clippy::too_many_arguments)]
fn ocr_cards_with_cache(
    engines: &mut Vec<OcrEngine>,
    tiers: &Tiers,
    strip: &StripView,
    game: RECT,
    count: usize,
    indices: &[usize],
    hashes: &[u64],
    cache: &TitleCache,
    use_cache: bool,
) -> Result<Vec<CardRead>> {
    let mut reads = Vec::with_capacity(indices.len());
    let mut uncached = Vec::new();
    for &index in indices {
        if use_cache {
            if let Some(&hash) = hashes.get(index)
                && let Some(stats) = cache.lookup(game, hash, tiers)
            {
                reads.push((
                    index,
                    Some(CardChoice::Augment(stats)),
                    Sample {
                        matched: true,
                        score: 1.0,
                        lines: vec!["[cache]".to_string()],
                        ..Sample::default()
                    },
                ));
                continue;
            }
            let icon_box = icon_rect(game, count, index);
            if let Some(hit) = augment_icons::match_in_strip(strip.pixels, strip.rect, icon_box)
                && let Some(stats) = tiers.by_id(hit.id)
            {
                reads.push((
                    index,
                    Some(CardChoice::Augment(stats)),
                    Sample {
                        matched: true,
                        score: hit.score as f64,
                        lines: vec![format!("[icon:{}:{:.2}]", hit.id, hit.score)],
                        ..Sample::default()
                    },
                ));
                continue;
            }
        }
        uncached.push(index);
    }
    if !uncached.is_empty() {
        if engines.is_empty() {
            // Single lazy engine: 1.0 ms/card (~3 ms for 3 cards) while saving ~60 MB RAM & ~12 threads.
            *engines = english_ocr_pool(1)?;
        }
        reads.extend(ocr_cards(engines, tiers, strip, game, count, &uncached)?);
    }
    Ok(reads)
}

type Cards = (Vec<Option<CardChoice>>, Vec<Sample>);

/// Reads a whole `count`-card offer in one pass (using `cache` + icon matching when enabled).
#[allow(clippy::too_many_arguments)]
fn read_layout(
    engines: &mut Vec<OcrEngine>,
    tiers: &Tiers,
    strip: &StripView,
    game: RECT,
    count: usize,
    hashes: &[u64],
    cache: &TitleCache,
    use_cache: bool,
) -> Result<Cards> {
    let all: Vec<usize> = (0..count).collect();
    let mut cards = vec![None; count];
    let mut samples = vec![Sample::default(); count];
    for (index, stats, sample) in ocr_cards_with_cache(
        engines, tiers, strip, game, count, &all, hashes, cache, use_cache,
    )? {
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

/// How many polls (~300 ms at 25 ms idle ticks) an unchanged idle frame is skipped before retry.
const IDLE_RECHECK_POLLS: u8 = 12;

/// Consecutive unreadable polls before an open offer is considered closed.
const CLOSE_AFTER_EMPTY: u8 = 3;

/// Consecutive transient misses before an already-recognized card slot is downgraded to `?`
/// (~260 ms at 33 ms active ticks — outlasts League's white diagonal shimmer sweep).
const SLOT_MISS_GRACE: u8 = 8;

/// Polls (~75 ms) to wait when an opening offer has only 2/3 cards so the 3rd card finishes
/// sliding in before painting a `?` badge.
const PARTIAL_OPEN_GRACE: u8 = 3;

/// Minimum recognized cards required before an automatic offer opens (prevents 1-card false
/// positives from the Shop or Tab Scoreboard).
const MIN_AUTO_CARDS: usize = 2;

/// Consecutive pixel-gate passes (~1s at 25 ms ticks) with zero valid offer before saving diag.
const GATE_MISS_THRESHOLD: u8 = 40;

/// What a [`Scanner::poll_offer`] call found.
pub enum OfferEvent {
    /// No OCR ran: no offer is open, or the open offer's card pixels haven't changed.
    Unchanged,
    /// A new offer opened, or one or more cards changed (only those were re-OCR'd).
    Updated {
        count: usize,
        cards: Vec<Option<CardChoice>>,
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

/// Stateful offer tracker for the polling loop: two-stage DXGI capture (GDI fallback),
/// shimmer-proof card signatures, title-hash cache, pure-Rust icon ZNCC, and lazy single-engine OCR.
pub struct Scanner {
    engines: Vec<OcrEngine>,
    capturer: StripCapturer,
    cache: TitleCache,
    active_count: Option<usize>,
    card_sigs: Vec<CardSig>,
    slot_misses: Vec<u8>,
    cards: Vec<Option<CardChoice>>,
    samples: Vec<Sample>,
    last_idle_hash: u64,
    empty_streak: u8,
    idle_skips: u8,
    partial_wait: u8,
    open_ticks: u8,
    gate_miss_streak: u8,
}

impl Scanner {
    /// Creates a scanner that loads its single WinRT `OcrEngine` lazily on first OCR fallback,
    /// keeping idle RAM minimal (~8-12 MB instead of ~80+ MB).
    pub fn new_lazy() -> Self {
        let cache_path = crate::tray::data_dir().map(|dir| dir.join("title-cache.tsv"));
        Self::with_cache_path(Vec::new(), cache_path)
    }

    pub fn with_cache_path(engines: Vec<OcrEngine>, cache_path: Option<PathBuf>) -> Self {
        Self {
            engines,
            capturer: StripCapturer::new(),
            cache: TitleCache::load(cache_path),
            active_count: None,
            card_sigs: Vec::new(),
            slot_misses: Vec::new(),
            cards: Vec::new(),
            samples: Vec::new(),
            last_idle_hash: 0,
            empty_streak: 0,
            idle_skips: 0,
            partial_wait: 0,
            open_ticks: 0,
            gate_miss_streak: 0,
        }
    }

    /// True while an augment or anvil offer is currently open on screen.
    pub fn is_offer_open(&self) -> bool {
        self.active_count.is_some()
    }

    /// Forgets the open offer so the next poll starts from scratch.
    pub fn reset(&mut self) {
        self.active_count = None;
        self.card_sigs.clear();
        self.slot_misses.clear();
        self.cards.clear();
        self.samples.clear();
        self.empty_streak = 0;
        self.idle_skips = 0;
        self.partial_wait = 0;
        self.open_ticks = 0;
        self.last_idle_hash = 0;
        self.gate_miss_streak = 0;
    }

    /// Drops DXGI D3D11, GDI DIB, and lazy WinRT `OcrEngine` when League loses focus so out-of-game
    /// memory stays minimal (~8-12 MB).
    pub fn release_idle_resources(&mut self) {
        self.reset();
        self.engines.clear();
        self.capturer.release_resources();
    }

    fn learn_from_offer(
        &mut self,
        tiers: &Tiers,
        game: RECT,
        hashes: &[u64],
        cards: &[Option<CardChoice>],
        samples: &[Sample],
    ) {
        if cards.iter().flatten().count() < MIN_AUTO_CARDS {
            return;
        }
        // Only cache Augment titles; Stat Anvils roll different numeric magnitudes per offer.
        for ((&hash, card), sample) in hashes.iter().zip(cards.iter()).zip(samples.iter()) {
            if let Some(CardChoice::Augment(stats)) = card
                && sample.score >= CACHE_MIN_SCORE
                && let Some(id) = tiers.id_of(*stats)
            {
                self.cache.remember(game, hash, id);
            }
        }
        self.cache.flush_async();
    }

    pub fn poll_offer(&mut self, tiers: &Tiers, game: RECT) -> Result<OfferEvent> {
        let offer_open = self.active_count.is_some();
        let allow_unchanged = offer_open || self.last_idle_hash != 0;
        let strip = match self
            .capturer
            .capture_fast(game, allow_unchanged, !offer_open)
        {
            CaptureFrame::Fresh(strip) => strip,
            CaptureFrame::Unchanged | CaptureFrame::Unavailable => {
                return Ok(OfferEvent::Unchanged);
            }
        };
        match self.active_count {
            Some(count) => {
                self.open_ticks = self.open_ticks.wrapping_add(1);
                let retry_missing = self.open_ticks % 3 == 0;
                let sigs = card_signatures(&strip, game, count);
                let changed: Vec<usize> = (0..count)
                    .filter(|&index| {
                        (retry_missing && self.cards.get(index).copied().flatten().is_none())
                            || self
                                .card_sigs
                                .get(index)
                                .is_none_or(|prev| sig_changed(prev, &sigs[index]))
                    })
                    .collect();
                if changed.is_empty() {
                    return Ok(OfferEvent::Unchanged);
                }
                if !has_card_title_contrast(strip.pixels, strip.rect, game) {
                    self.reset();
                    return Ok(OfferEvent::Closed);
                }
                let hashes = card_hashes(&strip, game, count);
                let mut cards = self.cards.clone();
                let mut samples = self.samples.clone();
                let mut fresh_any = false;
                let mut fresh_all_none = true;
                for (index, stats, sample) in ocr_cards_with_cache(
                    &mut self.engines,
                    tiers,
                    &strip,
                    game,
                    count,
                    &changed,
                    &hashes,
                    &self.cache,
                    true,
                )? {
                    if stats.is_some() {
                        fresh_any = true;
                        fresh_all_none = false;
                        self.slot_misses[index] = 0;
                        cards[index] = stats;
                        samples[index] = sample;
                    } else if cards[index].is_some() {
                        // Do not flash `?` when a white shimmer sweeps over an already-read card.
                        self.slot_misses[index] = self.slot_misses[index].saturating_add(1);
                        if self.slot_misses[index] >= SLOT_MISS_GRACE {
                            cards[index] = None;
                            samples[index] = sample;
                        }
                    } else {
                        samples[index] = sample;
                    }
                }
                if !fresh_any && fresh_all_none && changed.len() == count {
                    self.empty_streak += 1;
                    if self.empty_streak >= CLOSE_AFTER_EMPTY {
                        self.reset();
                        return Ok(OfferEvent::Closed);
                    }
                    return Ok(OfferEvent::Unchanged);
                }
                if cards.iter().all(Option::is_none) {
                    self.empty_streak += 1;
                    if self.empty_streak >= CLOSE_AFTER_EMPTY {
                        self.reset();
                        return Ok(OfferEvent::Closed);
                    }
                    return Ok(OfferEvent::Unchanged);
                }
                self.empty_streak = 0;
                // Only commit a slot's signature when it matched (so we retry right after shimmer).
                for &index in &changed {
                    if cards[index].is_some() && self.slot_misses[index] == 0 {
                        self.card_sigs[index] = sigs[index];
                    }
                }
                self.learn_from_offer(tiers, game, &hashes, &cards, &samples);
                if cards == self.cards {
                    return Ok(OfferEvent::Unchanged);
                }
                self.cards = cards;
                self.samples = samples;
                Ok(self.updated(count))
            }
            None => {
                let Some(primary) = preferred_layout(strip.pixels, strip.rect, game) else {
                    self.idle_skips = 0;
                    self.partial_wait = 0;
                    self.gate_miss_streak = 0;
                    return Ok(OfferEvent::Unchanged);
                };
                let hash = strip_hash(strip.pixels, strip.rect);
                if hash == self.last_idle_hash
                    && self.partial_wait == 0
                    && self.idle_skips < IDLE_RECHECK_POLLS
                {
                    self.idle_skips += 1;
                    return Ok(OfferEvent::Unchanged);
                }
                self.last_idle_hash = hash;
                self.idle_skips = 0;
                let secondary = if primary == 3 { 4 } else { 3 };
                for count in [primary, secondary] {
                    let hashes = card_hashes(&strip, game, count);
                    let (cards, samples) = read_layout(
                        &mut self.engines,
                        tiers,
                        &strip,
                        game,
                        count,
                        &hashes,
                        &self.cache,
                        true,
                    )?;
                    let recognized = cards.iter().flatten().count();
                    if recognized >= MIN_AUTO_CARDS {
                        // If one card is still sliding in / shimmering, wait up to ~75 ms so the
                        // offer opens cleanly as 3/3 with zero `?` flash.
                        if recognized < count && self.partial_wait < PARTIAL_OPEN_GRACE {
                            self.partial_wait += 1;
                            return Ok(OfferEvent::Unchanged);
                        }
                        let sigs = card_signatures(&strip, game, count);
                        self.partial_wait = 0;
                        self.gate_miss_streak = 0;
                        self.learn_from_offer(tiers, game, &hashes, &cards, &samples);
                        self.open(sigs, count, cards, samples);
                        return Ok(self.updated(count));
                    }
                    // Skip secondary layout if it didn't even pass the contrast gate.
                    if count == primary {
                        let secondary_hits = (0..secondary)
                            .filter(|&index| {
                                slot_has_title(
                                    strip.pixels,
                                    strip.rect,
                                    card_rect(game, secondary, index),
                                )
                            })
                            .count();
                        if secondary_hits < MIN_AUTO_CARDS {
                            break;
                        }
                    }
                }
                self.partial_wait = 0;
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

    /// Manual scan (F8): bypasses the title-hash cache and icon matcher for a fresh OCR read.
    pub fn force_scan(&mut self, tiers: &Tiers, game: RECT) -> Result<Scan> {
        let strip = match self.capturer.capture_fast(game, false, false) {
            CaptureFrame::Fresh(strip) => strip,
            _ => return Ok((3, vec![None; 3], vec![Sample::default(); 3])),
        };
        let primary = preferred_layout(strip.pixels, strip.rect, game).unwrap_or(3);
        let secondary = if primary == 3 { 4 } else { 3 };
        let hashes = card_hashes(&strip, game, primary);
        let (mut count, mut cards, mut samples, mut chosen_hashes) = {
            let (cards, samples) = read_layout(
                &mut self.engines,
                tiers,
                &strip,
                game,
                primary,
                &hashes,
                &self.cache,
                false,
            )?;
            (primary, cards, samples, hashes)
        };
        if cards.iter().flatten().count() < MIN_AUTO_CARDS {
            let alt_hashes = card_hashes(&strip, game, secondary);
            let (alt_cards, alt_samples) = read_layout(
                &mut self.engines,
                tiers,
                &strip,
                game,
                secondary,
                &alt_hashes,
                &self.cache,
                false,
            )?;
            if alt_cards.iter().flatten().count() > cards.iter().flatten().count() {
                count = secondary;
                cards = alt_cards;
                samples = alt_samples;
                chosen_hashes = alt_hashes;
            }
        }
        if cards.iter().any(Option::is_some) {
            let sigs = card_signatures(&strip, game, count);
            self.learn_from_offer(tiers, game, &chosen_hashes, &cards, &samples);
            self.open(sigs, count, cards.clone(), samples.clone());
        }
        Ok((count, cards, samples))
    }

    fn open(
        &mut self,
        sigs: Vec<CardSig>,
        count: usize,
        cards: Vec<Option<CardChoice>>,
        samples: Vec<Sample>,
    ) {
        self.card_sigs = sigs;
        self.slot_misses = vec![0; count];
        self.active_count = Some(count);
        self.cards = cards;
        self.samples = samples;
        self.empty_streak = 0;
        self.open_ticks = 0;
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

/// A full read: card count, per-card choices (Augments or Stat Anvils), per-card samples.
pub type Scan = (usize, Vec<Option<CardChoice>>, Vec<Sample>);

/// The most confident title among the OCR lines along with its match score. Adjacent lines are
/// also tried joined, because the glow on a hovered card can split its title ("In" / "rnal Conduit").
fn best_title_scored(tiers: &Tiers, lines: &[String]) -> Option<(CardStats, f64)> {
    let joined = lines.windows(2).map(|pair| pair.join(" "));
    lines
        .iter()
        .cloned()
        .chain(joined)
        .filter_map(|text| tiers.recognize(&text))
        .max_by(|a, b| a.1.total_cmp(&b.1))
}

#[cfg(test)]
fn best_title(tiers: &Tiers, lines: &[String]) -> Option<CardStats> {
    best_title_scored(tiers, lines).map(|(stats, _)| stats)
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
                let icon = icon_rect(GAME, count, index);
                let shift = ((icon.bottom - icon.top) / 20).max(1);
                assert!(icon.left >= strip.left && icon.right <= strip.right);
                assert!(icon.top - shift >= strip.top && icon.bottom + shift <= strip.bottom);
            }
        }
        let outer = [card_rect(GAME, 4, 0), card_rect(GAME, 4, 3)];
        assert_eq!(strip.left, outer[0].left);
        assert_eq!(strip.right, outer[1].right);
        assert_eq!(strip.bottom, outer[0].bottom);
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

    #[test]
    fn preferred_layout_distinguishes_three_and_four_card_offers() {
        let rect = strip_rect(GAME).unwrap();
        let three = synthetic_strip(120, 3, &[0, 1, 2], 0);
        assert_eq!(preferred_layout(&three, rect, GAME), Some(3));
        let four = synthetic_strip(120, 4, &[0, 1, 2, 3], 0);
        assert_eq!(preferred_layout(&four, rect, GAME), Some(4));
        let idle = synthetic_strip(120, 3, &[], 0);
        assert_eq!(preferred_layout(&idle, rect, GAME), None);
    }

    #[test]
    fn title_cache_matches_by_resolution_and_hash() {
        let data = crate::tiers::Dataset::load();
        let tiers = data.tiers();
        let mut cache = TitleCache::load(None);
        assert!(cache.lookup(GAME, 0xdead_beef, &tiers).is_none());
        cache.remember(GAME, 0xdead_beef, "jeweled_gauntlet");
        let hit = cache.lookup(GAME, 0xdead_beef, &tiers).expect("cache hit");
        assert_eq!(data.augment_id(hit), Some("jeweled_gauntlet"));
        // Different resolution does not collide.
        let other = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert!(cache.lookup(other, 0xdead_beef, &tiers).is_none());
    }
}
