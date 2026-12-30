//! Putting a picture on the clipboard, taken from ref-board's `copy_image`.
//!
//! Not `navigator.clipboard.write`: in WebView2 that raises a permission prompt the user
//! would have to answer for a plain Ctrl+C.

const BI_BITFIELDS: u32 = 3;
const LCS_SRGB: u32 = 0x7352_4742; // 'sRGB'
const LCS_GM_IMAGES: u32 = 4;
const DIBV5_HEADER_LEN: usize = 124;

/// The PNG under the registered `"PNG"` format, plus a `CF_DIBV5` for the apps that only
/// take a bitmap (Windows synthesizes the older bitmap formats from that).
///
/// `owner` is the handle of one of our windows, and must be a real one: opened with none, the
/// clipboard is not locked against another program that also opens it with none (clipboard
/// managers do, at every change), which then takes it over halfway through the copy.
pub(crate) fn copy_png(owner: isize, png: &[u8]) -> Result<(), String> {
    clipboard::put(owner, png, &dibv5_from_png(png)?)
}

/// `png` decoded into a packed `CF_DIBV5` — see `dibv5`.
pub(crate) fn dibv5_from_png(png: &[u8]) -> Result<Vec<u8>, String> {
    let mut decoder = png::Decoder::new_with_limits(
        std::io::Cursor::new(png),
        // The default 64 MiB cap is a 4096² RGBA image — smaller than a phone photo.
        png::Limits { bytes: 1 << 31 },
    );
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let unreadable = |e: png::DecodingError| format!("Not a readable PNG: {e}");
    let mut reader = decoder.read_info().map_err(unreadable)?;
    let size = reader.output_buffer_size().ok_or_else(too_large)?;
    let mut buf = vec![0; size];
    let info = reader.next_frame(&mut buf).map_err(unreadable)?;
    let channels = match info.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        // EXPAND turns a palette into RGB(A), so this would be a decoder bug.
        png::ColorType::Indexed => return Err("Palette PNG came out unexpanded.".into()),
    };
    dibv5(info.width, info.height, channels, &buf, info.line_size)
}

fn too_large() -> String {
    "That image is too large to copy.".into()
}

/// A packed `CF_DIBV5` from top-down rows of 8-bit grey / grey+alpha / RGB /
/// RGBA pixels (`channels` 1–4), `stride` bytes apart: a 124-byte
/// `BITMAPV5HEADER`, 32bpp `BI_BITFIELDS` with an alpha mask, then bottom-up
/// BGRA rows. Straight (unpremultiplied) alpha — the same shape browsers
/// publish for an image with transparency.
fn dibv5(w: u32, h: u32, channels: usize, pixels: &[u8], stride: usize) -> Result<Vec<u8>, String> {
    let (w, h) = (w as usize, h as usize);
    if w == 0 || h == 0 || stride < w * channels || pixels.len() < stride * h {
        return Err(format!("Pixel data doesn't fit a {w}x{h} image."));
    }
    let pixel_bytes = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .filter(|&n| n <= u32::MAX as usize)
        .ok_or_else(too_large)?;

    let mut dib = Vec::with_capacity(DIBV5_HEADER_LEN + pixel_bytes);
    dib.extend_from_slice(&(DIBV5_HEADER_LEN as u32).to_le_bytes()); // bV5Size
    dib.extend_from_slice(&(w as i32).to_le_bytes()); // bV5Width
    dib.extend_from_slice(&(h as i32).to_le_bytes()); // bV5Height: positive = bottom-up
    dib.extend_from_slice(&1u16.to_le_bytes()); // bV5Planes
    dib.extend_from_slice(&32u16.to_le_bytes()); // bV5BitCount
    dib.extend_from_slice(&BI_BITFIELDS.to_le_bytes()); // bV5Compression
    dib.extend_from_slice(&(pixel_bytes as u32).to_le_bytes()); // bV5SizeImage
    dib.extend_from_slice(&[0; 16]); // pels per metre x/y, colours used/important
    for mask in [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000] {
        dib.extend_from_slice(&mask.to_le_bytes()); // R, G, B, A
    }
    dib.extend_from_slice(&LCS_SRGB.to_le_bytes()); // bV5CSType
    dib.extend_from_slice(&[0; 48]); // endpoints + gamma: unused for sRGB
    dib.extend_from_slice(&LCS_GM_IMAGES.to_le_bytes()); // bV5Intent
    dib.extend_from_slice(&[0; 12]); // profile data, profile size, reserved
    debug_assert_eq!(dib.len(), DIBV5_HEADER_LEN);

    for row in pixels.chunks_exact(stride).take(h).rev() {
        for px in row[..w * channels].chunks_exact(channels) {
            let [r, g, b, a] = match *px {
                [v] => [v, v, v, 255],
                [v, a] => [v, v, v, a],
                [r, g, b] => [r, g, b, 255],
                [r, g, b, a] => [r, g, b, a],
                _ => unreachable!(),
            };
            dib.extend_from_slice(&[b, g, r, a]);
        }
    }
    Ok(dib)
}

#[cfg(target_os = "windows")]
mod clipboard {
    use std::ffi::c_void;

    type Handle = *mut c_void;

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(owner: Handle) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, mem: Handle) -> Handle;
        fn RegisterClipboardFormatW(name: *const u16) -> u32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> Handle;
        fn GlobalLock(mem: Handle) -> *mut c_void;
        fn GlobalUnlock(mem: Handle) -> i32;
        fn GlobalFree(mem: Handle) -> Handle;
    }

    const GMEM_MOVEABLE: u32 = 0x0002;
    pub(super) const CF_DIBV5: u32 = 17;

    /// Closes the clipboard on every way out, `?` included — a clipboard left
    /// open is locked for every app on the desktop.
    struct Opened;
    impl Drop for Opened {
        fn drop(&mut self) {
            unsafe { CloseClipboard() };
        }
    }

    fn open(owner: isize) -> Result<Opened, String> {
        // Clipboard managers open it for a moment on every change, so a refusal
        // or two is routine, not a failure.
        for _ in 0..20 {
            if unsafe { OpenClipboard(owner as Handle) } != 0 {
                return Ok(Opened);
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        Err("The clipboard is busy — another app is holding it open.".into())
    }

    /// The clipboard owns the memory once `SetClipboardData` accepts it; until
    /// then it's ours to free.
    fn set(format: u32, bytes: &[u8]) -> Result<(), String> {
        unsafe {
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if mem.is_null() {
                return Err("Not enough memory to copy that image.".into());
            }
            let dst = GlobalLock(mem);
            if dst.is_null() {
                GlobalFree(mem);
                return Err("Not enough memory to copy that image.".into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst as *mut u8, bytes.len());
            GlobalUnlock(mem);
            if SetClipboardData(format, mem).is_null() {
                GlobalFree(mem);
                return Err("Windows would not take the image.".into());
            }
        }
        Ok(())
    }

    /// Both formats are built BEFORE this opens the clipboard: holding it open
    /// through a decode stalls every other app that touches it.
    pub fn put(owner: isize, png: &[u8], dib: &[u8]) -> Result<(), String> {
        let name: Vec<u16> = "PNG".encode_utf16().chain([0]).collect();
        let png_format = unsafe { RegisterClipboardFormatW(name.as_ptr()) };

        let _opened = open(owner)?;
        if unsafe { EmptyClipboard() } == 0 {
            return Err("Could not take over the clipboard.".into());
        }
        // Placement order is the order readers enumerate formats in, so the
        // one that keeps transparency goes first.
        if png_format != 0 {
            set(png_format, png)?;
        }
        set(CF_DIBV5, dib)
    }
}

#[cfg(not(target_os = "windows"))]
mod clipboard {
    pub fn put(_owner: isize, _png: &[u8], _dib: &[u8]) -> Result<(), String> {
        Err("Copying images is only built for Windows.".into())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::{
        ptr::{null, null_mut},
        sync::atomic::{AtomicBool, Ordering},
        thread::sleep,
        time::Duration,
    };
    use windows_sys::{
        w,
        Win32::{
            System::{DataExchange as board, StationsAndDesktops as station},
            UI::WindowsAndMessaging::CreateWindowExW,
        },
    };

    /// On a window station of its own, which has its own clipboard: the user's is not
    /// touched. A reader that opens it at every change stands in for a clipboard manager.
    #[test]
    fn every_copy_lands_beside_a_clipboard_manager() {
        let owner = unsafe {
            let own = station::CreateWindowStationW(null(), 0, 0x000F_037F, null());
            assert!(!own.is_null() && station::SetProcessWindowStation(own) != 0);
            let desktop = station::CreateDesktopW(w!("clipboard-test"), null(), null_mut(), 0, 0x1000_0000, null());
            assert!(!desktop.is_null() && station::SetThreadDesktop(desktop) != 0);
            CreateWindowExW(0, w!("STATIC"), null(), 0, 0, 0, 0, 0, null_mut(), null_mut(), null_mut(), null())
        };
        assert!(!owner.is_null());

        let pixels: Vec<u8> = (0..640 * 480 * 4u32).map(|i| (i * 7 % 251) as u8).collect();
        let png = crate::frames::encode_png(640, 480, &pixels).unwrap();
        let done = AtomicBool::new(false);
        let failed: Vec<String> = std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut seen = 0;
                while !done.load(Ordering::Relaxed) {
                    let now = unsafe { board::GetClipboardSequenceNumber() };
                    if now != seen {
                        seen = now;
                        unsafe {
                            if board::OpenClipboard(null_mut()) != 0 {
                                board::GetClipboardData(super::clipboard::CF_DIBV5);
                                board::CloseClipboard();
                            }
                        }
                    }
                    sleep(Duration::from_millis(1));
                }
            });
            let failed = (0..30)
                .filter_map(|_| {
                    sleep(Duration::from_millis(10));
                    super::copy_png(owner as isize, &png).err()
                })
                .collect();
            done.store(true, Ordering::Relaxed);
            failed
        });
        assert!(failed.is_empty(), "{} of 30 copies failed: {failed:?}", failed.len());
    }
}
