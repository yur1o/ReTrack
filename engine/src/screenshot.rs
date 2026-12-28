//! A picture of one window, for the Discord message.
use crate::{model::Target, target::win};
use std::{io, ptr::null_mut};
use windows_sys::Win32::{Foundation::HWND, Graphics::Gdi::*, UI::WindowsAndMessaging::*};

#[link(name = "dwmapi", kind = "raw-dylib")]
unsafe extern "system" {
    fn DwmFlush() -> i32;
}

/// Discord takes files up to 10 MB
const LIMIT: usize = 9_500_000;

pub struct Screenshot {
    width: u32,
    height: u32,
    /// Red, green, blue
    pixels: Vec<u8>,
}

/// The inside of the target's window, or of the window in front without a target. Leaves out our own window.
pub fn take(target: Option<&Target>, ours: isize) -> io::Result<Screenshot> {
    let _pixels = win::real_pixels();
    let ours = ours as HWND;
    let window = match target {
        Some(t) => win::find(t),
        None => win::front_window(),
    };
    let place = window.and_then(win::place).ok_or_else(|| io::Error::other("the window is not open"))?;
    unsafe {
        SetWindowDisplayAffinity(ours, WDA_EXCLUDEFROMCAPTURE);
        // Our window is gone from the picture once Windows has drawn the screen again
        DwmFlush();
        DwmFlush();
        let shot = copy(place.x, place.y, place.width, place.height);
        SetWindowDisplayAffinity(ours, WDA_NONE);
        shot
    }
}

unsafe fn copy(x: i32, y: i32, width: i32, height: i32) -> io::Result<Screenshot> {
    let mut info = BITMAPINFO::default();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width,
        // Negative means the top row comes first
        biHeight: -height,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    let mut raw = vec![0u8; width as usize * height as usize * 4];
    let copied = unsafe {
        let screen = GetDC(null_mut());
        let memory = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        let old = SelectObject(memory, bitmap);
        let ok = BitBlt(memory, 0, 0, width, height, screen, x, y, SRCCOPY) != 0;
        SelectObject(memory, old);
        let rows = GetDIBits(memory, bitmap, 0, height as u32, raw.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);
        DeleteObject(bitmap);
        DeleteDC(memory);
        ReleaseDC(null_mut(), screen);
        ok && rows == height
    };
    if !copied {
        return Err(io::Error::other("Windows did not allow it"));
    }
    let pixels = raw.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    Ok(Screenshot { width: width as u32, height: height as u32, pixels })
}

impl Screenshot {
    /// PNG file, made smaller until Discord accepts it
    pub fn png(mut self) -> io::Result<Vec<u8>> {
        loop {
            let file = self.encode()?;
            if file.len() <= LIMIT {
                return Ok(file);
            }
            self.halve();
        }
    }

    fn encode(&self) -> io::Result<Vec<u8>> {
        let mut file = Vec::new();
        let mut png = png::Encoder::new(&mut file, self.width, self.height);
        png.set_color(png::ColorType::Rgb);
        png.set_compression(png::Compression::Fast);
        png.write_header()?.write_image_data(&self.pixels)?;
        Ok(file)
    }

    /// Keeps every second pixel
    fn halve(&mut self) {
        let row = self.width as usize * 3;
        let (width, height) = ((self.width / 2).max(1), (self.height / 2).max(1));
        self.pixels = (0..height as usize)
            .flat_map(|y| (0..width as usize).map(move |x| y * 2 * row + x * 2 * 3))
            .flat_map(|at| [self.pixels[at], self.pixels[at + 1], self.pixels[at + 2]])
            .collect();
        (self.width, self.height) = (width, height);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens a small window for a moment
    #[test]
    #[ignore]
    fn takes_a_window_and_leaves_ours_out() {
        let mut w = win::testing::TestWindow::open(false);
        std::thread::sleep(std::time::Duration::from_millis(300));
        let (place, target) = (win::place(w.hwnd as HWND).unwrap(), win::describe(w.hwnd as HWND));
        let seen = take(target.as_ref(), 0);
        // Now the window counts as ours, so the picture shows what is behind it
        let behind = take(target.as_ref(), w.hwnd as isize);
        w.close();
        let (seen, behind) = (seen.unwrap(), behind.unwrap());
        assert_eq!((seen.width as i32, seen.height as i32), (place.width, place.height));
        assert_ne!(seen.pixels, behind.pixels);
        std::fs::write(std::env::temp_dir().join("retrack-test.png"), seen.png().unwrap()).unwrap();
        assert!(take(Some(&Target { exe: "none.exe".into(), title: "".into(), width: 1, height: 1 }), 0).is_err());
    }

    #[test]
    fn halving_keeps_the_right_pixels() {
        // 5 by 4, each pixel holds its own place
        let pixels = (0..4u8).flat_map(|y| (0..5u8).flat_map(move |x| [x, y, 9])).collect();
        let mut s = Screenshot { width: 5, height: 4, pixels };
        s.halve();
        assert_eq!((s.width, s.height), (2, 2));
        assert_eq!(s.pixels, [0, 0, 9, 2, 0, 9, 0, 2, 9, 2, 2, 9]);
        assert!(s.png().unwrap().starts_with(b"\x89PNG"));
    }

    #[test]
    fn big_pictures_get_under_the_limit() {
        // Noise cannot be compressed
        let mut n = 1u32;
        let mut noise = || {
            n = n.wrapping_mul(1664525).wrapping_add(1013904223);
            (n >> 24) as u8
        };
        let (width, height) = (2560, 1440);
        let pixels = (0..width * height * 3).map(|_| noise()).collect();
        let file = Screenshot { width, height, pixels }.png().unwrap();
        assert!(file.len() <= LIMIT, "{}", file.len());
    }
}
