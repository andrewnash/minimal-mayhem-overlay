//! Lightweight diagnostic bundle collector for failures and one-key bug reports (`Ctrl+Shift+D`).
//! Saves `state.json` plus compressed JPEG screenshots (via Windows' built-in WinRT `BitmapEncoder`,
//! no extra crates) under `%LOCALAPPDATA%\MinimalMayhemOverlay\diag\<stamp>-<reason>\` and prunes
//! older folders automatically so disk usage stays bounded.

use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use windows::{
    Graphics::Imaging::{BitmapAlphaMode, BitmapEncoder, BitmapPixelFormat},
    Storage::Streams::{DataReader, InMemoryRandomAccessStream},
    Win32::{Foundation::RECT, Graphics::Gdi::*},
};

/// Keep at most this many diagnostic folders on disk (~10–15 MB worst case with JPEG).
pub const MAX_DIAG_BUNDLES: usize = 30;

#[derive(Serialize)]
pub struct DiagContext {
    pub reason: String,
    pub timestamp_ms: u128,
    pub patch: String,
    pub source_patch: String,
    pub game_rect: Option<[i32; 4]>,
    pub resolution: Option<[i32; 2]>,
    pub champion: Option<String>,
    pub lane_override: String,
    pub compact: bool,
    pub picked_augments: Vec<String>,
    pub my_items: Vec<u32>,
    pub enemies: Vec<(String, Vec<u32>)>,
    pub is_dead: bool,
    pub game_time: f64,
    pub current_gold: f64,
    pub ability_power: f64,
    pub attack_damage: f64,
    pub last_offer: Vec<String>,
    pub build_rows: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

pub fn diag_dir() -> Option<PathBuf> {
    crate::tray::data_dir().map(|dir| dir.join("diag"))
}

pub fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis())
}

/// Captures a screen rectangle as top-down 32-bit BGRA pixels (used only on demand for diagnostics).
pub fn capture_rect_bgra(rect: RECT) -> Option<(Vec<u8>, i32, i32)> {
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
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
        let mut pixels = vec![0u8; (width * height * 4) as usize];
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
            let old = SelectObject(memory, bitmap.into());
            let copied = BitBlt(
                memory,
                0,
                0,
                width,
                height,
                Some(screen),
                rect.left,
                rect.top,
                SRCCOPY,
            );
            SelectObject(memory, old);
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
        (rows == height).then_some((pixels, width, height))
    }
}

/// Encodes BGRA pixels as JPEG using Windows' built-in WinRT encoder (fast and ~100x smaller than BMP).
fn encode_jpeg(pixels: &[u8], width: i32, height: i32) -> windows::core::Result<Vec<u8>> {
    let stream = InMemoryRandomAccessStream::new()?;
    let encoder = BitmapEncoder::CreateAsync(BitmapEncoder::JpegEncoderId()?, &stream)?.join()?;
    encoder.SetPixelData(
        BitmapPixelFormat::Bgra8,
        BitmapAlphaMode::Ignore,
        width as u32,
        height as u32,
        96.0,
        96.0,
        pixels,
    )?;
    encoder.FlushAsync()?.join()?;
    let size = stream.Size()? as u32;
    let input = stream.GetInputStreamAt(0)?;
    let reader = DataReader::CreateDataReader(&input)?;
    reader.LoadAsync(size)?.join()?;
    let mut out = vec![0u8; size as usize];
    reader.ReadBytes(&mut out)?;
    Ok(out)
}

/// 2x box-downscaled 32-bit BMP fallback when WinRT JPEG encoding is unavailable.
fn fallback_bmp(pixels: &[u8], width: i32, height: i32) -> Vec<u8> {
    let dw = (width / 2).max(1);
    let dh = (height / 2).max(1);
    let mut body = Vec::with_capacity((dw * dh * 4) as usize);
    for y in 0..dh {
        let sy = (y * 2).min(height - 1);
        for x in 0..dw {
            let sx = (x * 2).min(width - 1);
            let at = ((sy * width + sx) * 4) as usize;
            if let Some(px) = pixels.get(at..at + 4) {
                body.extend_from_slice(px);
            } else {
                body.extend_from_slice(&[0; 4]);
            }
        }
    }
    let mut file = Vec::with_capacity(54 + body.len());
    file.extend_from_slice(b"BM");
    file.extend_from_slice(&(54 + body.len() as u32).to_le_bytes());
    file.extend_from_slice(&0u32.to_le_bytes());
    file.extend_from_slice(&54u32.to_le_bytes());
    file.extend_from_slice(&40u32.to_le_bytes());
    file.extend_from_slice(&dw.to_le_bytes());
    file.extend_from_slice(&(-dh).to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&32u16.to_le_bytes());
    file.extend_from_slice(&[0; 24]);
    file.extend_from_slice(&body);
    file
}

fn save_image(
    dir: &Path,
    stem: &str,
    pixels: &[u8],
    width: i32,
    height: i32,
) -> std::io::Result<()> {
    if pixels.is_empty() || width <= 0 || height <= 0 {
        return Ok(());
    }
    match encode_jpeg(pixels, width, height) {
        Ok(jpg) if !jpg.is_empty() => fs::write(dir.join(format!("{stem}.jpg")), jpg),
        _ => fs::write(
            dir.join(format!("{stem}.bmp")),
            fallback_bmp(pixels, width, height),
        ),
    }
}

fn sanitize_reason(reason: &str) -> String {
    let clean: String = reason
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    if clean.is_empty() {
        "diag".to_string()
    } else {
        clean
    }
}

/// Saves a self-contained diagnostic bundle under `base` and prunes bundles beyond `max_bundles`.
pub fn save_bundle_in(
    base: &Path,
    ctx: &DiagContext,
    screen: Option<(&[u8], i32, i32)>,
    strip: Option<(&[u8], i32, i32)>,
    max_bundles: usize,
) -> std::io::Result<PathBuf> {
    fs::create_dir_all(base)?;
    let folder = base.join(format!(
        "{}-{}",
        ctx.timestamp_ms,
        sanitize_reason(&ctx.reason)
    ));
    fs::create_dir_all(&folder)?;
    let json = serde_json::to_string_pretty(ctx).unwrap_or_else(|_| "{}".to_string());
    fs::write(folder.join("state.json"), json)?;
    if let Some((pixels, w, h)) = screen {
        save_image(&folder, "screen", pixels, w, h)?;
    }
    if let Some((pixels, w, h)) = strip {
        save_image(&folder, "strip", pixels, w, h)?;
    }
    prune_bundles(base, max_bundles);
    Ok(folder)
}

pub fn save_bundle(
    ctx: &DiagContext,
    screen: Option<(&[u8], i32, i32)>,
    strip: Option<(&[u8], i32, i32)>,
) -> std::io::Result<PathBuf> {
    let base = diag_dir()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no LOCALAPPDATA"))?;
    save_bundle_in(&base, ctx, screen, strip, MAX_DIAG_BUNDLES)
}

fn prune_bundles(base: &Path, max_bundles: usize) {
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    let excess = dirs.len().saturating_sub(max_bundles);
    for old in &dirs[..excess] {
        let _ = fs::remove_dir_all(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ctx(ts: u128, reason: &str) -> DiagContext {
        DiagContext {
            reason: reason.to_string(),
            timestamp_ms: ts,
            patch: "26.23".to_string(),
            source_patch: "16.23".to_string(),
            game_rect: Some([640, 0, 4480, 1440]),
            resolution: Some([3840, 1440]),
            champion: Some("tristana".to_string()),
            lane_override: "Auto".to_string(),
            compact: false,
            picked_augments: vec!["escapade".to_string()],
            my_items: vec![3032, 3031],
            enemies: vec![("alistar".to_string(), vec![3084])],
            is_dead: false,
            game_time: 635.0,
            current_gold: 1144.0,
            ability_power: 0.0,
            attack_damage: 280.0,
            last_offer: vec!["escAPADe".to_string()],
            build_rows: vec!["Next: Mortal Reminder".to_string()],
            note: None,
        }
    }

    #[test]
    fn saves_compressed_bundle_and_prunes_oldest() {
        unsafe {
            let _ = windows::Win32::System::WinRT::RoInitialize(
                windows::Win32::System::WinRT::RO_INIT_MULTITHREADED,
            );
        }
        let dir = std::env::temp_dir().join(format!("mayhem-diag-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let pixels = vec![80u8; 32 * 16 * 4];
        for i in 1..=4u128 {
            let ctx = sample_ctx(1_000 + i, "manual");
            let folder =
                save_bundle_in(&dir, &ctx, Some((&pixels, 32, 16)), None, 2).expect("save bundle");
            assert!(folder.join("state.json").exists());
            assert!(folder.join("screen.jpg").exists() || folder.join("screen.bmp").exists());
        }
        let kept: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(kept.len(), 2);
        assert!(kept.iter().any(|n| n.starts_with("1003-")));
        assert!(kept.iter().any(|n| n.starts_with("1004-")));
        let _ = fs::remove_dir_all(&dir);
    }
}
