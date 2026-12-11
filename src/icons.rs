use std::{collections::HashMap, sync::OnceLock};
use windows::Win32::Graphics::Gdi::*;

pub const SIZE: i32 = 20;
const PIXEL_BYTES: usize = (SIZE * SIZE * 4) as usize;
pub type Icon = &'static [u8; PIXEL_BYTES];

fn index() -> &'static HashMap<String, Icon> {
    static INDEX: OnceLock<HashMap<String, Icon>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut map = HashMap::with_capacity(256);
        let mut atlas = include_bytes!("../data/item-icons.bin").as_slice();
        while let Some((&length, rest)) = atlas.split_first() {
            let Some((key, rest)) = rest.split_at_checked(length.into()) else {
                break;
            };
            let Some((pixels, rest)) = rest.split_at_checked(PIXEL_BYTES) else {
                break;
            };
            if let (Ok(name), Ok(icon)) = (std::str::from_utf8(key), pixels.try_into()) {
                map.insert(name.to_ascii_lowercase(), icon);
            }
            atlas = rest;
        }
        map
    })
}

pub fn find(name: &str) -> Option<Icon> {
    index().get(&name.to_ascii_lowercase()).copied()
}

fn bitmap_info() -> BITMAPINFO {
    let mut info = BITMAPINFO::default();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: SIZE,
        biHeight: -SIZE,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    info
}

pub fn draw(dc: HDC, x: i32, y: i32, icon: Icon) {
    let info = bitmap_info();
    unsafe {
        SetDIBitsToDevice(
            dc,
            x,
            y,
            SIZE as u32,
            SIZE as u32,
            0,
            0,
            0,
            SIZE as u32,
            icon.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_a_real_icon_to_a_gdi_surface() {
        let icon = find("Essence Reaver").unwrap();
        let (before, after) = unsafe {
            let mut pixels = std::ptr::null_mut();
            let surface =
                CreateDIBSection(None, &bitmap_info(), DIB_RGB_COLORS, &mut pixels, None, 0)
                    .unwrap();
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, surface.into());
            PatBlt(dc, 0, 0, SIZE, SIZE, BLACKNESS).unwrap();
            let before = [GetPixel(dc, 10, 6).0, GetPixel(dc, 10, 13).0];
            draw(dc, 0, 0, icon);
            let after = [GetPixel(dc, 10, 6).0, GetPixel(dc, 10, 13).0];
            SelectObject(dc, old);
            let _ = DeleteDC(dc);
            let _ = DeleteObject(surface.into());
            (before, after)
        };
        // GDI can transform colors to match the active display profile.
        assert_eq!(before, [0; 2]);
        assert_ne!(after, before);
        assert_ne!(after[0], after[1]);
    }
}
