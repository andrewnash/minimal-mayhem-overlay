use std::slice;
use windows::{
    Win32::{
        Foundation::{HMODULE, RECT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0},
            Direct3D11::*,
            Dxgi::{
                Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
                CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
                DXGI_OUTDUPL_FRAME_INFO, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
                IDXGIResource,
            },
        },
    },
    core::Interface,
};

/// Result of attempting a DXGI strip capture.
pub enum DxgiCapture {
    /// A new desktop frame touched the strip; read the BGRA buffer via [`DxgiCapturer::cached`].
    Fresh,
    /// The desktop did not change inside the strip since the last frame (zero copy / zero stall).
    Unchanged,
    /// Session is healthy, but no GPU frame has arrived yet for this rect (fall back once to GDI).
    NeedInitialFrame,
}

/// GPU-backed DXGI Desktop Duplication capturer for one horizontal strip on a single output.
/// Falls back cleanly to GDI in [`crate::scan::StripCapturer`] if DXGI is unavailable or lost.
pub struct DxgiCapturer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    output_rect: RECT,
    staging: Option<ID3D11Texture2D>,
    staging_size: (u32, u32),
    probe_staging: Option<ID3D11Texture2D>,
    probe_size: (u32, u32),
    pixels: Vec<u8>,
    last_rect: Option<RECT>,
    dirty_buf: Vec<RECT>,
    has_frame: bool,
}

// DXGI / D3D11 handles are only ever accessed from `&mut self` on the single scanner worker.
unsafe impl Send for DxgiCapturer {}

impl DxgiCapturer {
    /// Opens DXGI Desktop Duplication on the output whose desktop bounds contain `strip`.
    pub fn open_for(strip: RECT) -> Option<Self> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut adapter_index = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_index) {
                adapter_index += 1;
                let mut output_index = 0u32;
                while let Ok(output) = adapter.EnumOutputs(output_index) {
                    output_index += 1;
                    let Ok(desc) = output.GetDesc() else {
                        continue;
                    };
                    let bounds = desc.DesktopCoordinates;
                    if strip.left >= bounds.left
                        && strip.right <= bounds.right
                        && strip.top >= bounds.top
                        && strip.bottom <= bounds.bottom
                    {
                        let output1: IDXGIOutput1 = output.cast().ok()?;
                        let mut device = None;
                        let mut context = None;
                        let feature_levels = [D3D_FEATURE_LEVEL_11_0];
                        D3D11CreateDevice(
                            &adapter,
                            D3D_DRIVER_TYPE_UNKNOWN,
                            HMODULE::default(),
                            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                            Some(&feature_levels),
                            D3D11_SDK_VERSION,
                            Some(&mut device),
                            None,
                            Some(&mut context),
                        )
                        .ok()?;
                        let device = device?;
                        let context = context?;
                        let duplication = output1.DuplicateOutput(&device).ok()?;
                        return Some(Self {
                            device,
                            context,
                            duplication,
                            output_rect: bounds,
                            staging: None,
                            staging_size: (0, 0),
                            probe_staging: None,
                            probe_size: (0, 0),
                            pixels: Vec::new(),
                            last_rect: None,
                            dirty_buf: Vec::new(),
                            has_frame: false,
                        });
                    }
                }
            }
            None
        }
    }

    pub fn contains(&self, strip: RECT) -> bool {
        strip.left >= self.output_rect.left
            && strip.right <= self.output_rect.right
            && strip.top >= self.output_rect.top
            && strip.bottom <= self.output_rect.bottom
    }

    /// Returns the last captured frame if its geometry matches `strip`.
    pub fn cached(&self, strip: RECT) -> Option<&[u8]> {
        (self.has_frame && self.last_rect == Some(strip)).then_some(self.pixels.as_slice())
    }

    /// Acquires the latest desktop frame with zero wait. When `probe` is `Some((probe_rect, check))`,
    /// first copies only the tiny `probe_rect` ribbon (~80-130 KB, 30x smaller than the full strip)
    /// and skips the full strip readback unless `check(pixels, probe_w, probe_h)` returns true.
    /// Returns `Err(())` when the duplication session was lost and must be recreated.
    pub fn capture_with_probe<F>(
        &mut self,
        strip: RECT,
        probe: Option<(RECT, F)>,
    ) -> Result<DxgiCapture, ()>
    where
        F: FnOnce(&[u8], i32, i32) -> bool,
    {
        let width = (strip.right - strip.left) as u32;
        let height = (strip.bottom - strip.top) as u32;
        if width == 0 || height == 0 || !self.contains(strip) {
            return Err(());
        }
        let rect_changed = self.last_rect != Some(strip);
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        let acquired = unsafe {
            self.duplication
                .AcquireNextFrame(0, &mut frame_info, &mut resource)
        };
        if let Err(err) = acquired {
            if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                // No new GPU frame arrived since the previous call.
                if self.has_frame && !rect_changed {
                    return Ok(DxgiCapture::Unchanged);
                }
                // Keep the DXGI session alive; caller can grab one initial frame via GDI.
                return Ok(DxgiCapture::NeedInitialFrame);
            }
            return Err(());
        }

        // Always release the acquired desktop frame before returning.
        let result = self.read_acquired_frame(
            strip,
            width,
            height,
            rect_changed,
            &frame_info,
            resource,
            probe,
        );
        let _ = unsafe { self.duplication.ReleaseFrame() };
        match result {
            Ok(true) => Ok(DxgiCapture::Fresh),
            Ok(false) => Ok(DxgiCapture::Unchanged),
            Err(()) => Err(()),
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn capture(&mut self, strip: RECT) -> Result<DxgiCapture, ()> {
        self.capture_with_probe(strip, None::<(RECT, fn(&[u8], i32, i32) -> bool)>)
    }

    #[allow(clippy::too_many_arguments)]
    fn read_acquired_frame<F>(
        &mut self,
        strip: RECT,
        width: u32,
        height: u32,
        rect_changed: bool,
        frame_info: &DXGI_OUTDUPL_FRAME_INFO,
        resource: Option<IDXGIResource>,
        probe: Option<(RECT, F)>,
    ) -> Result<bool, ()>
    where
        F: FnOnce(&[u8], i32, i32) -> bool,
    {
        let rel = RECT {
            left: strip.left - self.output_rect.left,
            top: strip.top - self.output_rect.top,
            right: strip.right - self.output_rect.left,
            bottom: strip.bottom - self.output_rect.top,
        };
        // If we already have a frame for this exact strip and DWM reported dirty rects, skip the
        // GPU->CPU copy completely when none of the dirty rects overlap our strip.
        if self.has_frame
            && !rect_changed
            && frame_info.LastPresentTime != 0
            && frame_info.TotalMetadataBufferSize > 0
            && !self.strip_is_dirty(rel, frame_info.TotalMetadataBufferSize)
        {
            return Ok(false);
        }
        // Cursor-only frame (no desktop image update) when we already have this strip cached.
        if self.has_frame && !rect_changed && frame_info.LastPresentTime == 0 {
            return Ok(false);
        }

        let desktop: ID3D11Texture2D = resource.ok_or(())?.cast().map_err(|_| ())?;

        // Two-stage probe: during idle gameplay, read only a thin ~12-row ribbon (~80-130 KB)
        // to check for dark card panels before copying the full ~3.8 MB strip.
        if let Some((probe_rect, check)) = probe
            && self.contains(probe_rect)
        {
            let pw = (probe_rect.right - probe_rect.left) as u32;
            let ph = (probe_rect.bottom - probe_rect.top) as u32;
            if pw > 0 && ph > 0 {
                self.ensure_probe_staging(pw, ph)?;
                let staging = self.probe_staging.as_ref().ok_or(())?;
                let prel = D3D11_BOX {
                    left: (probe_rect.left - self.output_rect.left) as u32,
                    top: (probe_rect.top - self.output_rect.top) as u32,
                    front: 0,
                    right: (probe_rect.right - self.output_rect.left) as u32,
                    bottom: (probe_rect.bottom - self.output_rect.top) as u32,
                    back: 1,
                };
                let pass = unsafe {
                    self.context.CopySubresourceRegion(
                        staging,
                        0,
                        0,
                        0,
                        0,
                        &desktop,
                        0,
                        Some(&prel),
                    );
                    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                    self.context
                        .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                        .map_err(|_| ())?;
                    let row_bytes = (pw * 4) as usize;
                    let total = row_bytes * ph as usize;
                    let pitch = mapped.RowPitch as usize;
                    let src_ptr = mapped.pData as *const u8;
                    let pass = if pitch == row_bytes {
                        check(slice::from_raw_parts(src_ptr, total), pw as i32, ph as i32)
                    } else {
                        let mut tight = Vec::with_capacity(total);
                        for y in 0..ph as usize {
                            tight.extend_from_slice(slice::from_raw_parts(
                                src_ptr.add(y * pitch),
                                row_bytes,
                            ));
                        }
                        check(&tight, pw as i32, ph as i32)
                    };
                    self.context.Unmap(staging, 0);
                    pass
                };
                if !pass {
                    return Ok(false);
                }
            }
        }

        self.ensure_staging(width, height)?;
        let staging = self.staging.as_ref().ok_or(())?;

        let region = D3D11_BOX {
            left: rel.left as u32,
            top: rel.top as u32,
            front: 0,
            right: rel.right as u32,
            bottom: rel.bottom as u32,
            back: 1,
        };
        unsafe {
            self.context
                .CopySubresourceRegion(staging, 0, 0, 0, 0, &desktop, 0, Some(&region));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|_| ())?;
            let row_bytes = (width * 4) as usize;
            let total = row_bytes * height as usize;
            self.pixels.resize(total, 0);
            let pitch = mapped.RowPitch as usize;
            let src_ptr = mapped.pData as *const u8;
            if pitch == row_bytes {
                let src = slice::from_raw_parts(src_ptr, total);
                self.pixels.copy_from_slice(src);
            } else {
                for y in 0..height as usize {
                    let src = slice::from_raw_parts(src_ptr.add(y * pitch), row_bytes);
                    self.pixels[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(src);
                }
            }
            self.context.Unmap(staging, 0);
        }
        self.last_rect = Some(strip);
        self.has_frame = true;
        Ok(true)
    }

    fn strip_is_dirty(&mut self, rel_strip: RECT, meta_bytes: u32) -> bool {
        let max_rects = (meta_bytes as usize) / size_of::<RECT>();
        if max_rects == 0 {
            return true;
        }
        if self.dirty_buf.len() < max_rects {
            self.dirty_buf.resize(max_rects, RECT::default());
        }
        let mut needed = 0u32;
        let ok = unsafe {
            self.duplication.GetFrameDirtyRects(
                (self.dirty_buf.len() * size_of::<RECT>()) as u32,
                self.dirty_buf.as_mut_ptr(),
                &mut needed,
            )
        };
        if ok.is_err() {
            // If dirty rects couldn't be queried (or were access-lost), conservatively copy.
            if ok.err().is_some_and(|e| e.code() == DXGI_ERROR_ACCESS_LOST) {
                return true;
            }
            return true;
        }
        let count = (needed as usize) / size_of::<RECT>();
        if count == 0 {
            // Metadata buffer may hold move rects rather than dirty rects; copy to be safe.
            return true;
        }
        self.dirty_buf[..count]
            .iter()
            .any(|dirty| rects_intersect(*dirty, rel_strip))
    }

    fn ensure_staging(&mut self, width: u32, height: u32) -> Result<(), ()> {
        if self.staging.is_some() && self.staging_size == (width, height) {
            return Ok(());
        }
        self.staging = Some(self.create_staging(width, height)?);
        self.staging_size = (width, height);
        Ok(())
    }

    fn ensure_probe_staging(&mut self, width: u32, height: u32) -> Result<(), ()> {
        if self.probe_staging.is_some() && self.probe_size == (width, height) {
            return Ok(());
        }
        self.probe_staging = Some(self.create_staging(width, height)?);
        self.probe_size = (width, height);
        Ok(())
    }

    fn create_staging(&self, width: u32, height: u32) -> Result<ID3D11Texture2D, ()> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut texture = None;
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut texture))
                .map_err(|_| ())?;
        }
        texture.ok_or(())
    }
}

fn rects_intersect(a: RECT, b: RECT) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_intersection_checks_overlap_accurately() {
        let strip = RECT {
            left: 500,
            top: 400,
            right: 2500,
            bottom: 700,
        };
        assert!(rects_intersect(
            strip,
            RECT {
                left: 600,
                top: 450,
                right: 700,
                bottom: 500,
            }
        ));
        assert!(!rects_intersect(
            strip,
            RECT {
                left: 0,
                top: 0,
                right: 400,
                bottom: 400,
            }
        ));
        // Edge-touching does not intersect.
        assert!(!rects_intersect(
            strip,
            RECT {
                left: 2500,
                top: 400,
                right: 2600,
                bottom: 700,
            }
        ));
    }
}
