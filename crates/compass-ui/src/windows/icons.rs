use super::actions::{is_item_list, Apartment};
use super::event_bell::EventBell;
use super::settings_pages::Loaded as WindowsSettingsLoader;
use crate::shell_icon::is_shell_item;
use crate::shell_icon::workers::{Doorbell, Extractor, Icon};
use crate::windows_settings::{id_of, Destination};
use compass_core::native;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::SIZE;
use windows::Win32::System::Com::IBindCtx;
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromIDList, SHCreateItemFromParsingName, SIIGBF_ICONONLY,
};

fn straighten(pixels: &mut [u8]) {
    let (pixels, _) = pixels.as_chunks_mut::<4>();
    // No alpha anywhere: an old icon format, opaque.
    let no_alpha = pixels.iter().all(|pixel| pixel[3] == 0);
    for pixel in pixels {
        let [blue, green, red, alpha] = *pixel;
        if no_alpha {
            *pixel = [red, green, blue, 255];
            continue;
        }
        let straight = |colour: u8| -> u8 {
            match alpha {
                0 => 0,
                255 => colour,
                _ => {
                    let alpha = u32::from(alpha);
                    ((u32::from(colour) * 255 + alpha / 2) / alpha).min(255) as u8
                }
            }
        };
        *pixel = [straight(red), straight(green), straight(blue), alpha];
    }
}

fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|error| error.to_string())?;
    writer
        .write_image_data(rgba)
        .map_err(|error| error.to_string())?;
    writer.finish().map_err(|error| error.to_string())?;
    Ok(png)
}

pub fn accepted(path: &str) -> Option<String> {
    let path = path.replace('/', "\\");
    (Path::new(&path).is_absolute() || is_shell_item(&path)).then_some(path)
}

pub struct Shell {
    pub windows_settings: Arc<WindowsSettingsLoader>,
}

impl Extractor for Shell {
    type Bell = EventBell;
    type Thread = Apartment;

    fn bell(&self) -> Result<EventBell, String> {
        EventBell::new()
    }

    fn enter(&self) -> Result<Apartment, String> {
        Apartment::enter().map_err(|error| error.to_string())
    }

    fn extract(&self, path: &str, size: u32) -> Result<Icon, String> {
        if let Some(id) = id_of(path) {
            let settings = self.windows_settings.current();
            let Some(Destination::ControlPanel { item, .. }) =
                settings.get(id).map(|setting| &setting.destination)
            else {
                return Err("not an item of the Control Panel".into());
            };
            return Ok(Icon {
                png: listed_icon_png(item, size)?,
                is_dir: false,
            });
        }
        Ok(Icon {
            png: shell_icon_png(path, size)?,
            is_dir: native::path(Path::new(path)).is_dir(),
        })
    }
}

fn shell_icon_png(path: &str, size: u32) -> Result<Vec<u8>, String> {
    let mut name = native::units(path);
    name.push(0);
    // SAFETY: `name` is NUL-terminated UTF-16 and outlives the call; the
    // caller's thread is in a COM apartment.
    let factory = unsafe { SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None::<&IBindCtx>) };
    icon_png(&factory.map_err(|error| error.to_string())?, size)
}

fn listed_icon_png(item: &[u8], size: u32) -> Result<Vec<u8>, String> {
    if !is_item_list(item) {
        return Err("not an item ID list".into());
    }
    // SAFETY: a well-formed list (checked above) that outlives the call, which
    // copies it; the caller's thread is in a COM apartment.
    let factory = unsafe { SHCreateItemFromIDList(item.as_ptr().cast()) };
    icon_png(&factory.map_err(|error| error.to_string())?, size)
}

fn icon_png(factory: &IShellItemImageFactory, size: u32) -> Result<Vec<u8>, String> {
    let side = i32::try_from(size).map_err(|error| error.to_string())?;
    // SAFETY: a live interface; the bitmap returned is ours to delete
    // (`Bitmap`). ICONONLY: never a thumbnail, which would read the file.
    let bitmap = Bitmap(
        unsafe { factory.GetImage(SIZE { cx: side, cy: side }, SIIGBF_ICONONLY) }
            .map_err(|error| error.to_string())?,
    );
    let (width, height, mut pixels) = bitmap.pixels()?;
    straighten(&mut pixels);
    encode_png(width, height, &pixels)
}

struct Bitmap(windows::Win32::Graphics::Gdi::HBITMAP);

impl Bitmap {
    fn pixels(&self) -> Result<(u32, u32, Vec<u8>), String> {
        use windows::Win32::Graphics::Gdi::{
            CreateCompatibleDC, DeleteDC, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
            BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        };
        let mut header = BITMAP::default();
        // SAFETY: `header` is a BITMAP and the size given is its size.
        let written = unsafe {
            GetObjectW(
                self.0.into(),
                std::mem::size_of::<BITMAP>() as i32,
                Some((&mut header as *mut BITMAP).cast()),
            )
        };
        if written == 0 {
            return Err("cannot read the icon bitmap".into());
        }
        let (width, height) = (header.bmWidth, header.bmHeight.unsigned_abs());
        let (Ok(width), Ok(height)) = (u32::try_from(width), i32::try_from(height)) else {
            return Err("the icon bitmap has an impossible size".into());
        };
        if !(1..=1024).contains(&width) || !(1..=1024).contains(&height) {
            return Err(format!("the icon bitmap is {width}x{height}"));
        }
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                // Negative: rows top down, whatever the bitmap's own orientation.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        // SAFETY: a memory DC compatible with the screen, deleted below.
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return Err("cannot create a device context".into());
        }
        // SAFETY: `pixels` holds exactly `height` rows of `width` 32-bit
        // pixels, the layout `info` asks for, and the bitmap is selected into
        // no DC.
        let rows = unsafe {
            GetDIBits(
                dc,
                self.0,
                0,
                height as u32,
                Some(pixels.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            )
        };
        // SAFETY: the DC created above, deleted once.
        let _ = unsafe { DeleteDC(dc) };
        if rows != height {
            return Err("cannot read the icon's pixels".into());
        }
        Ok((width, height as u32, pixels))
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: the Shell gave us this bitmap, it is in no DC, and it is
        // deleted once.
        let _ = unsafe { windows::Win32::Graphics::Gdi::DeleteObject(self.0.into()) };
    }
}

impl Doorbell for EventBell {
    fn ring(&self) {
        self.signal();
    }

    fn wait(&self) {
        if !self.pump_until_signalled() {
            // The wait failed: the pause keeps a lasting failure from spinning.
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests;
