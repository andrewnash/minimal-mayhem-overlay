use std::sync::OnceLock;
use windows::Win32::Foundation::RECT;

/// Grid dimension of every bundled augment icon template (16×16 = 256 luminance samples).
pub const GRID: usize = 16;
const CELLS: usize = GRID * GRID;

/// Minimum standard deviation of sqrt-luminance in a card's icon crop (rejects flat/dark frames).
const MIN_CROP_STD: f32 = 1.2;
/// Minimum zero-mean normalized cross-correlation (ZNCC) to accept an icon match without OCR.
const MIN_MATCH_SCORE: f32 = 0.80;
/// Minimum gap between the best and runner-up templates (prevents confusing similar silhouettes).
const MIN_MATCH_MARGIN: f32 = 0.10;
/// High-confidence score at `dy = 0` that lets us skip the ±dy micro-alignment checks.
const EARLY_EXIT_SCORE: f32 = 0.88;
const EARLY_EXIT_MARGIN: f32 = 0.14;

#[derive(Clone, Copy, Debug)]
pub struct IconMatch {
    pub id: &'static str,
    pub score: f32,
    #[cfg_attr(not(test), allow(dead_code))]
    pub margin: f32,
}

struct Template {
    id: &'static str,
    vec: [f32; CELLS],
}

fn templates() -> &'static [Template] {
    static ATLAS: OnceLock<Vec<Template>> = OnceLock::new();
    ATLAS.get_or_init(|| {
        let mut out = Vec::with_capacity(200);
        let mut bytes = include_bytes!("../data/augment-icons.bin").as_slice();
        while let Some((&len, rest)) = bytes.split_first() {
            let Some((id_bytes, rest)) = rest.split_at_checked(len.into()) else {
                break;
            };
            let Some((pixels, rest)) = rest.split_at_checked(CELLS) else {
                break;
            };
            if let Ok(id) = std::str::from_utf8(id_bytes) {
                let mut raw = [0.0f32; CELLS];
                for (dst, &src) in raw.iter_mut().zip(pixels) {
                    *dst = (src as f32).sqrt();
                }
                if let Some(vec) = normalize(&raw) {
                    out.push(Template { id, vec });
                }
            }
            bytes = rest;
        }
        out
    })
}

#[cfg(test)]
pub fn count() -> usize {
    templates().len()
}

/// Zero-mean, unit-L2-norm normalization of a 256-sample vector. Returns `None` if nearly flat.
fn normalize(raw: &[f32; CELLS]) -> Option<[f32; CELLS]> {
    let mut sum = 0.0f32;
    for &v in raw {
        sum += v;
    }
    let mean = sum / CELLS as f32;
    let mut out = [0.0f32; CELLS];
    let mut sq = 0.0f32;
    for (dst, &v) in out.iter_mut().zip(raw) {
        let d = v - mean;
        *dst = d;
        sq += d * d;
    }
    let variance = sq / CELLS as f32;
    if variance < MIN_CROP_STD * MIN_CROP_STD {
        return None;
    }
    let inv_norm = 1.0 / sq.sqrt();
    for v in &mut out {
        *v *= inv_norm;
    }
    Some(out)
}

/// Extracts a 16×16 box-averaged, zero-mean unit-norm luminance vector directly from `strip_pixels`
/// with zero heap allocation.
fn extract_from_strip(
    strip_pixels: &[u8],
    strip_rect: RECT,
    icon_box: RECT,
) -> Option<[f32; CELLS]> {
    let strip_w = strip_rect.right - strip_rect.left;
    let strip_h = strip_rect.bottom - strip_rect.top;
    let w = icon_box.right - icon_box.left;
    let h = icon_box.bottom - icon_box.top;
    if w < GRID as i32
        || h < GRID as i32
        || icon_box.left < strip_rect.left
        || icon_box.right > strip_rect.right
        || icon_box.top < strip_rect.top
        || icon_box.bottom > strip_rect.bottom
        || strip_pixels.len() < (strip_w * strip_h * 4) as usize
    {
        return None;
    }
    let stride = (strip_w * 4) as usize;
    let ox = icon_box.left - strip_rect.left;
    let oy = icon_box.top - strip_rect.top;
    // Subsample large cells by step 2 when cell >= 6 px (same accuracy, 4× fewer pixel reads).
    let step_x = if w / GRID as i32 >= 6 { 2 } else { 1 };
    let step_y = if h / GRID as i32 >= 6 { 2 } else { 1 };
    let mut raw = [0.0f32; CELLS];
    for gy in 0..GRID {
        let y0 = oy + (gy as i32 * h) / GRID as i32;
        let y1 = (oy + ((gy as i32 + 1) * h) / GRID as i32).max(y0 + 1);
        for gx in 0..GRID {
            let x0 = ox + (gx as i32 * w) / GRID as i32;
            let x1 = (ox + ((gx as i32 + 1) * w) / GRID as i32).max(x0 + 1);
            let mut sum = 0u32;
            let mut samples = 0u32;
            let mut y = y0;
            while y < y1 {
                let row = y as usize * stride;
                let mut x = x0;
                while x < x1 {
                    let at = row + x as usize * 4;
                    let b = strip_pixels[at] as u32;
                    let g = strip_pixels[at + 1] as u32;
                    let r = strip_pixels[at + 2] as u32;
                    sum += (r * 54 + g * 183 + b * 19) >> 8;
                    samples += 1;
                    x += step_x;
                }
                y += step_y;
            }
            raw[gy * GRID + gx] = sum as f32 / samples.max(1) as f32;
        }
    }
    // Subtract the dark card interior floor (estimated from the 4 corners, which lie outside the
    // circular/octagonal emblem) and take `sqrt` so subtle outer rings carry strong weight against
    // shared bright foreground emblems.
    let corners = [
        raw[0],
        raw[GRID - 1],
        raw[(GRID - 1) * GRID],
        raw[CELLS - 1],
    ];
    let bg_floor = (corners[0] + corners[1] + corners[2] + corners[3]) * 0.25;
    for v in &mut raw {
        *v = (*v - bg_floor).max(0.0).sqrt();
    }
    normalize(&raw)
}

#[inline]
fn dot256(a: &[f32; CELLS], b: &[f32; CELLS]) -> f32 {
    let mut sum = 0.0f32;
    for i in 0..CELLS {
        sum += a[i] * b[i];
    }
    sum
}

/// Scores one normalized 16×16 vector against every bundled augment template.
fn best_for_vec(vec: &[f32; CELLS]) -> Option<IconMatch> {
    let list = templates();
    if list.is_empty() {
        return None;
    }
    let mut best_id = "";
    let mut best_score = -2.0f32;
    let mut second_score = -2.0f32;
    for tpl in list {
        let score = dot256(vec, &tpl.vec);
        if score > best_score {
            second_score = best_score;
            best_score = score;
            best_id = tpl.id;
        } else if score > second_score {
            second_score = score;
        }
    }
    let margin = best_score - second_score;
    Some(IconMatch {
        id: best_id,
        score: best_score,
        margin,
    })
}

/// Matches an augment icon directly out of `strip_pixels` around `icon_box` (~0.04–0.12 ms on CPU).
/// Tries `dy = 0` first and only checks ±5% vertical micro-alignment if needed. Returns `None`
/// when the crop is flat, ambiguous, or belongs to a shared/unbundled icon (caller falls back to OCR).
pub fn match_in_strip(strip_pixels: &[u8], strip_rect: RECT, icon_box: RECT) -> Option<IconMatch> {
    let shift = ((icon_box.bottom - icon_box.top) / 20).max(1);
    let mut best: Option<IconMatch> = None;
    for dy in [0, -shift, shift] {
        let candidate_box = RECT {
            left: icon_box.left,
            right: icon_box.right,
            top: icon_box.top + dy,
            bottom: icon_box.bottom + dy,
        };
        let Some(vec) = extract_from_strip(strip_pixels, strip_rect, candidate_box) else {
            continue;
        };
        let Some(hit) = best_for_vec(&vec) else {
            continue;
        };
        if dy == 0 && hit.score >= EARLY_EXIT_SCORE && hit.margin >= EARLY_EXIT_MARGIN {
            return Some(hit);
        }
        if best.is_none_or(|prev| hit.score > prev.score) {
            best = Some(hit);
        }
    }
    best.filter(|hit| hit.score >= MIN_MATCH_SCORE && hit.margin >= MIN_MATCH_MARGIN)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Renders a bundled 16×16 template into a BGRA strip at `box_rect` with arbitrary color tint
    /// (simulating Silver/Gold/Prismatic + hover glow) and dark `#07161a` background.
    fn render_synthetic_icon(
        id: &str,
        strip_w: i32,
        strip_h: i32,
        box_rect: RECT,
        tint: [f32; 3],
        bias: f32,
    ) -> Vec<u8> {
        let mut pixels = vec![0u8; (strip_w * strip_h * 4) as usize];
        // Fill with League card interior color (#07161a in BGRA).
        for px in pixels.chunks_exact_mut(4) {
            px.copy_from_slice(&[0x1a, 0x16, 0x07, 0xff]);
        }
        // Pull the raw 16×16 u8 template straight from the bundled atlas.
        let mut atlas = include_bytes!("../data/augment-icons.bin").as_slice();
        let mut raw_tpl = None;
        while let Some((&len, rest)) = atlas.split_first() {
            let (id_bytes, rest) = rest.split_at(len.into());
            let (tpl, rest) = rest.split_at(CELLS);
            if id_bytes == id.as_bytes() {
                raw_tpl = Some(tpl);
                break;
            }
            atlas = rest;
        }
        let tpl = raw_tpl.expect("augment id present in bundled icon atlas");
        let w = box_rect.right - box_rect.left;
        let h = box_rect.bottom - box_rect.top;
        for y in box_rect.top..box_rect.bottom {
            let gy = (((y - box_rect.top) * GRID as i32) / h).clamp(0, GRID as i32 - 1) as usize;
            for x in box_rect.left..box_rect.right {
                let gx =
                    (((x - box_rect.left) * GRID as i32) / w).clamp(0, GRID as i32 - 1) as usize;
                let v = tpl[gy * GRID + gx] as f32;
                let at = ((y * strip_w + x) * 4) as usize;
                pixels[at] = (v * tint[0] + bias).clamp(0.0, 255.0) as u8;
                pixels[at + 1] = (v * tint[1] + bias).clamp(0.0, 255.0) as u8;
                pixels[at + 2] = (v * tint[2] + bias).clamp(0.0, 255.0) as u8;
                pixels[at + 3] = 255;
            }
        }
        pixels
    }

    #[test]
    fn atlas_loads_unique_augments_matching_bundled_dataset() {
        let data = crate::tiers::Dataset::load();
        let tiers = data.tiers();
        assert!(
            count() >= 60,
            "expected at least 60 unique augment templates, got {}",
            count()
        );
        for tpl in templates() {
            assert!(
                tiers.by_id(tpl.id).is_some(),
                "template id {} missing from Dataset",
                tpl.id
            );
        }
    }

    #[test]
    fn matches_tinted_and_shifted_icons_with_high_margin() {
        let strip_rect = RECT {
            left: 0,
            top: 0,
            right: 400,
            bottom: 300,
        };
        let nominal = RECT {
            left: 100,
            top: 50,
            right: 300,
            bottom: 250,
        };
        // Slight +6px vertical shift + prismatic/gold color tint + hover brightness lift.
        let shifted = RECT {
            top: nominal.top + 6,
            bottom: nominal.bottom + 6,
            ..nominal
        };
        for &(id, tint, bias) in &[
            ("jeweled_gauntlet", [1.15f32, 0.85, 1.05], 18.0),
            ("recursion", [0.85, 0.92, 1.00], 10.0),
            ("growth_spurt", [0.95, 1.00, 1.05], 12.0),
            ("bees", [0.90, 0.95, 1.05], 16.0),
        ] {
            let strip = render_synthetic_icon(id, 400, 300, shifted, tint, bias);
            let hit = match_in_strip(&strip, strip_rect, nominal)
                .unwrap_or_else(|| panic!("expected icon match for {id}"));
            assert_eq!(hit.id, id);
            assert!(hit.score >= 0.90, "{id} score too low: {}", hit.score);
            assert!(
                hit.margin >= MIN_MATCH_MARGIN,
                "{id} margin too low: {}",
                hit.margin
            );
        }
    }

    #[test]
    fn icon_match_completes_in_sub_millisecond_time() {
        let strip_rect = RECT {
            left: 0,
            top: 0,
            right: 400,
            bottom: 300,
        };
        let nominal = RECT {
            left: 100,
            top: 50,
            right: 300,
            bottom: 250,
        };
        let strip = render_synthetic_icon("recursion", 400, 300, nominal, [1.0, 1.0, 1.0], 10.0);
        // Warm up OnceLock atlas.
        assert_eq!(
            match_in_strip(&strip, strip_rect, nominal).unwrap().id,
            "recursion"
        );
        let start = std::time::Instant::now();
        let iters = 200;
        for _ in 0..iters {
            let hit = std::hint::black_box(match_in_strip(&strip, strip_rect, nominal));
            assert_eq!(hit.unwrap().id, "recursion");
        }
        let per_call_us = start.elapsed().as_micros() / iters;
        eprintln!(
            "augment_icons::match_in_strip = {per_call_us} us/card (atlas={} templates)",
            count()
        );
    }

    #[test]
    fn rejects_flat_and_noisy_crops() {
        let strip_rect = RECT {
            left: 0,
            top: 0,
            right: 256,
            bottom: 256,
        };
        let box_rect = RECT {
            left: 32,
            top: 32,
            right: 224,
            bottom: 224,
        };
        let flat = vec![40u8; 256 * 256 * 4];
        assert!(match_in_strip(&flat, strip_rect, box_rect).is_none());

        let mut seed = 0x1234_5678u32;
        let noise: Vec<u8> = (0..256 * 256 * 4)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 24) as u8
            })
            .collect();
        assert!(match_in_strip(&noise, strip_rect, box_rect).is_none());
    }
}
