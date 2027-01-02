//! What this process' own window shows, without anything that lies over it.

use std::ffi::c_void;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GdiFlush, HBITMAP, HDC, SelectObject,
};
use windows_sys::Win32::Storage::Xps::{PW_CLIENTONLY, PrintWindow};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, PW_RENDERFULLCONTENT};

/// Rows from the top, four bytes a pixel: blue, green, red and one without a meaning.
pub struct WindowPicture {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

struct Canvas(HDC);

impl Drop for Canvas {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: this made the device context and nothing uses it any more.
        unsafe { DeleteDC(self.0) };
    }
}

struct Bitmap(HBITMAP);

impl Drop for Bitmap {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: this made the bitmap, and it was taken out of the device context.
        unsafe { DeleteObject(self.0) };
    }
}

/// The inside of the window of the calling thread that has the keyboard, as it was shown last.
#[allow(unsafe_code)]
pub fn active_window_picture() -> Option<WindowPicture> {
    // SAFETY: it takes nothing, and answers only with a window of the calling thread.
    let window = unsafe { GetActiveWindow() };
    if window.is_null() {
        return None;
    }
    picture_of(window)
}

#[allow(unsafe_code)]
fn picture_of(window: HWND) -> Option<WindowPicture> {
    let mut inside = RECT::default();
    // SAFETY: `inside` takes the answer and lives through the call.
    if unsafe { GetClientRect(window, &raw mut inside) } == 0 {
        return None;
    }
    let (width, height) = (inside.right - inside.left, inside.bottom - inside.top);
    if width <= 0 || height <= 0 {
        return None;
    }
    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = u32::try_from(size_of_val(&info.bmiHeader)).ok()?;
    info.bmiHeader.biWidth = width;
    // Negative: the first row is the top one.
    info.bmiHeader.biHeight = -height;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB;

    // SAFETY: without another device context it makes one for the screen.
    let canvas = unsafe { CreateCompatibleDC(null_mut()) };
    if canvas.is_null() {
        return None;
    }
    let canvas = Canvas(canvas);
    let mut bits: *mut c_void = null_mut();
    // SAFETY: `info` and `bits` live through the call, and no file holds the pixels.
    let bitmap = unsafe {
        CreateDIBSection(
            canvas.0,
            &raw const info,
            DIB_RGB_COLORS,
            &raw mut bits,
            null_mut(),
            0,
        )
    };
    if bitmap.is_null() || bits.is_null() {
        return None;
    }
    let bitmap = Bitmap(bitmap);
    // SAFETY: both were made above and are alive.
    let before = unsafe { SelectObject(canvas.0, bitmap.0) };
    // SAFETY: the window belongs to this thread, and the device context has a bitmap of its size.
    let done = unsafe { PrintWindow(window, canvas.0, PW_CLIENTONLY | PW_RENDERFULLCONTENT) };
    // SAFETY: it takes nothing; the pixels are complete after it.
    unsafe { GdiFlush() };
    // SAFETY: `before` is what the device context held, so the bitmap can be deleted.
    unsafe { SelectObject(canvas.0, before) };
    if done == 0 {
        return None;
    }
    let (width, height) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
    let length = width.checked_mul(height)?.checked_mul(4)?;
    // SAFETY: a 32-bit section of this size has exactly these bytes, and `bitmap` still holds it.
    let pixels = unsafe { std::slice::from_raw_parts(bits.cast::<u8>(), length) }.to_vec();
    drop(bitmap);
    Some(WindowPicture {
        width,
        height,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_thread_without_a_window_has_no_picture() {
        assert!(super::active_window_picture().is_none());
    }
}
