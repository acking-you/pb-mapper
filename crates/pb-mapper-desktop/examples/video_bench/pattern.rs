use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
};
use windows::{
    Win32::{
        Foundation::{COLORREF, RECT},
        Graphics::{Dwm::DwmFlush, Gdi::*},
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

/// What the pattern window shows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Fill {
    /// A colour that changes, and a counter, every display refresh.
    Colour,
    /// Fresh noise every display refresh.
    Noise,
    /// A still page of text, painted once and again only when Windows
    /// asks the window to repaint.
    Text,
    /// That page scrolled up `SCROLL_ROWS` every display refresh, as a
    /// document is, until `Pattern::frozen` is set: then still, as
    /// `Text`, where it stopped.
    Scroll,
    /// One colour, painted once and again only when Windows asks the
    /// window to repaint.
    Still,
    /// `GREYS`' bands, painted once and again only when Windows asks
    /// the window to repaint.
    Greys,
    /// A colour that changes, and a counter, once a second.
    Second,
}

/// The grey levels of `Fill::Greys`' bands, left to right: black to
/// white in steps of 17.
pub const GREYS: [u8; 16] = [
    0, 17, 34, 51, 68, 85, 102, 119, 136, 153, 170, 187, 204, 221, 238, 255,
];

/// The rows `Fill::Scroll` moves the page up each display refresh.
const SCROLL_ROWS: i32 = 4;

/// A topmost window at physical desktop coordinates: a changing colour
/// or fresh noise every display refresh, a still page of text or
/// colour, a page of text that scrolls until frozen, or a colour that
/// changes once a second.
pub struct Pattern {
    stop: Arc<AtomicBool>,
    frozen: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Pattern {
    pub fn new(
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        fill: Fill,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let frozen = Arc::new(AtomicBool::new(false));
        let still_from = frozen.clone();
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let (width, height) = (i32::try_from(width)?, i32::try_from(height)?);
        let thread = std::thread::spawn(move || unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let window = match CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                w!("STATIC"),
                w!("pb-mapper capture benchmark"),
                WS_POPUP | WS_VISIBLE | WS_DISABLED,
                x,
                y,
                width,
                height,
                None,
                None,
                None,
                None,
            ) {
                Ok(window) => window,
                Err(e) => {
                    let _ = ready.send(Err(e.to_string()));
                    return;
                }
            };
            let _ = ready.send(Ok(()));
            let dc = GetDC(Some(window));
            let _ = SetBkMode(dc, TRANSPARENT);
            let _ = SetTextColor(dc, COLORREF(0x00ffffff));
            let noise = (fill == Fill::Noise)
                .then(|| Noise::new(dc, width, height))
                .flatten();
            let text = matches!(fill, Fill::Text | Fill::Scroll)
                .then(|| Text::new(dc, width, height))
                .flatten();
            let mut frame = 0u32;
            let mut message = MSG::default();
            // The text or colour is painted at first, and after each
            // repaint the window's own class made.
            let mut stale = true;
            let mut changed = std::time::Instant::now();
            // The page's row at the window's top.
            let mut offset = 0;
            while !done.load(Ordering::Acquire) {
                while PeekMessageW(&mut message, Some(window), 0, 0, PM_REMOVE).as_bool() {
                    stale |= message.message == WM_PAINT;
                    let _ = DispatchMessageW(&message);
                }
                if fill == Fill::Scroll
                    && !still_from.load(Ordering::Acquire)
                    && let Some(text) = &text
                {
                    offset = (offset + SCROLL_ROWS) % height.max(1);
                    text.paint(dc, offset);
                    if DwmFlush().is_err() {
                        break;
                    }
                    continue;
                }
                let once_a_second = fill == Fill::Second;
                let still = matches!(fill, Fill::Still | Fill::Greys);
                if text.is_some() || still || once_a_second {
                    if once_a_second && changed.elapsed() >= std::time::Duration::from_secs(1) {
                        changed = std::time::Instant::now();
                        frame = frame.wrapping_add(1);
                        stale = true;
                    }
                    if std::mem::take(&mut stale) {
                        match &text {
                            Some(text) => text.paint(dc, offset),
                            None if fill == Fill::Greys => paint_greys(dc, width, height),
                            None => paint_colour(dc, width, height, frame),
                        }
                    }
                    // Nothing to present: DwmFlush, which waits for
                    // the next present, may not wait on a still screen.
                    std::thread::sleep(std::time::Duration::from_millis(15));
                    continue;
                }
                if let Some(noise) = &noise {
                    noise.paint(dc, frame);
                    frame = frame.wrapping_add(1);
                    if DwmFlush().is_err() {
                        break;
                    }
                    continue;
                }
                paint_colour(dc, width, height, frame);
                frame = frame.wrapping_add(1);
                if DwmFlush().is_err() {
                    break;
                }
            }
            drop(noise);
            drop(text);
            let _ = ReleaseDC(Some(window), dc);
            let _ = DestroyWindow(window);
        });
        started
            .recv_timeout(std::time::Duration::from_secs(3))?
            .map_err(std::io::Error::other)?;
        Ok(Self {
            stop,
            frozen,
            thread: Some(thread),
        })
    }

    /// What freezes a `Fill::Scroll` page where it is, once set.
    pub fn frozen(&self) -> Arc<AtomicBool> {
        self.frozen.clone()
    }
}
impl Drop for Pattern {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Fill the window's `width` × `height` with `frame`'s colour, and
/// write its number.
unsafe fn paint_colour(dc: HDC, width: i32, height: i32, frame: u32) {
    let brush = unsafe {
        CreateSolidBrush(COLORREF(
            (frame.wrapping_mul(3) & 255)
                | ((frame.wrapping_mul(5) & 255) << 8)
                | ((frame.wrapping_mul(7) & 255) << 16),
        ))
    };
    let text: Vec<u16> = format!("Unique desktop presentation {frame}")
        .encode_utf16()
        .collect();
    unsafe {
        let _ = FillRect(
            dc,
            &RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            brush,
        );
        let _ = DeleteObject(brush.into());
        let _ = TextOutW(dc, 32, 32, &text);
    }
}

/// Fill the window's `width` × `height` with `GREYS`' bands, left to
/// right.
unsafe fn paint_greys(dc: HDC, width: i32, height: i32) {
    let bands = GREYS.len() as i32;
    for (band, level) in (0..).zip(GREYS) {
        let level = u32::from(level);
        unsafe {
            let brush = CreateSolidBrush(COLORREF(level | (level << 8) | (level << 16)));
            let _ = FillRect(
                dc,
                &RECT {
                    left: width * band / bands,
                    top: 0,
                    right: width * (band + 1) / bands,
                    bottom: height,
                },
                brush,
            );
            let _ = DeleteObject(brush.into());
        }
    }
}

/// A 32-bit bitmap the size of the window, refilled with xorshift noise.
struct Noise {
    memory: HDC,
    bitmap: HBITMAP,
    bits: *mut u64,
    words: usize,
    width: i32,
    height: i32,
}
impl Noise {
    unsafe fn new(dc: HDC, width: i32, height: i32) -> Option<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap =
            unsafe { CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()? };
        let memory = unsafe { CreateCompatibleDC(Some(dc)) };
        unsafe { SelectObject(memory, bitmap.into()) };
        Some(Self {
            memory,
            bitmap,
            bits: bits.cast(),
            words: (width as usize * height as usize) / 2,
            width,
            height,
        })
    }
    unsafe fn paint(&self, dc: HDC, frame: u32) {
        let words = unsafe { std::slice::from_raw_parts_mut(self.bits, self.words) };
        let mut state = 0x9e37_79b9_7f4a_7c15u64 ^ u64::from(frame).wrapping_mul(0xbf58_476d);
        for word in words {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *word = state;
        }
        let _ = unsafe {
            BitBlt(
                dc,
                0,
                0,
                self.width,
                self.height,
                Some(self.memory),
                0,
                0,
                SRCCOPY,
            )
        };
    }
}
impl Drop for Noise {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.memory);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

/// The lines of the text page, in turn: pangrams, code, the alphabet
/// and the glyphs a codec blurs together first.
const LINES: [&str; 5] = [
    "The quick brown fox jumps over the lazy dog. 0123456789 ",
    "fn encode(picture: &Nv12, budget: u32) -> Result<Unit> { cabac(budget / 8) } // ok ",
    "ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz !@#$%^&*()[]{}<>=+-_ ",
    "Sphinx of black quartz, judge my vow: 1 l I | i ! ; : , . ' \" ` ~ rn m vv w ",
    "Pack my box with five dozen liquor jugs. 3.14159 2.71828 1.41421 0x7fff_ffff ",
];

/// How each line is drawn, in turn: its height in pixels, face,
/// weight, ink (`0x00bbggrr`) and the band behind it, if any (a dark
/// one, as a dark theme's).
const STYLES: [(i32, PCWSTR, FONT_WEIGHT, u32, Option<u32>); 8] = [
    (13, w!("Segoe UI"), FW_NORMAL, 0x0000_0000, None),
    (15, w!("Consolas"), FW_NORMAL, 0x0040_4040, None),
    (11, w!("Segoe UI"), FW_NORMAL, 0x0000_0000, None),
    (20, w!("Times New Roman"), FW_NORMAL, 0x00a0_3000, None),
    (
        13,
        w!("Consolas"),
        FW_NORMAL,
        0x00e0_e0e0,
        Some(0x001e_1e1e),
    ),
    (16, w!("Segoe UI"), FW_BOLD, 0x0000_00c0, None),
    (12, w!("Tahoma"), FW_NORMAL, 0x0060_6060, None),
    (28, w!("Segoe UI"), FW_NORMAL, 0x0000_0000, None),
];

/// A still page of text, drawn once into a bitmap the size of the
/// window with the system's text rendering (ClearType), and copied to
/// the window when it needs painting.
struct Text {
    memory: HDC,
    bitmap: HBITMAP,
    width: i32,
    height: i32,
}
impl Text {
    unsafe fn new(dc: HDC, width: i32, height: i32) -> Option<Self> {
        let bitmap = unsafe { CreateCompatibleBitmap(dc, width, height) };
        if bitmap.is_invalid() {
            return None;
        }
        let memory = unsafe { CreateCompatibleDC(Some(dc)) };
        unsafe { SelectObject(memory, bitmap.into()) };
        let text = Self {
            memory,
            bitmap,
            width,
            height,
        };
        unsafe { text.draw() };
        Some(text)
    }

    /// White, then line after line until the page is full, each
    /// repeated across it.
    unsafe fn draw(&self) {
        let memory = self.memory;
        unsafe {
            let _ = PatBlt(memory, 0, 0, self.width, self.height, WHITENESS);
            let _ = SetBkMode(memory, TRANSPARENT);
        }
        let mut y = 8;
        for line in 0.. {
            if y >= self.height {
                break;
            }
            let (size, face, weight, ink, band) = STYLES[line % STYLES.len()];
            let advance = size * 3 / 2;
            if let Some(band) = band {
                unsafe {
                    let brush = CreateSolidBrush(COLORREF(band));
                    let _ = FillRect(
                        memory,
                        &RECT {
                            left: 0,
                            top: y,
                            right: self.width,
                            bottom: y + advance,
                        },
                        brush,
                    );
                    let _ = DeleteObject(brush.into());
                }
            }
            let words: Vec<u16> = LINES[line % LINES.len()].repeat(8).encode_utf16().collect();
            unsafe {
                let font = CreateFontW(
                    -size,
                    0,
                    0,
                    0,
                    weight.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    u32::from(DEFAULT_PITCH.0 | FF_DONTCARE.0),
                    face,
                );
                let previous = SelectObject(memory, font.into());
                let _ = SetTextColor(memory, COLORREF(ink));
                let _ = TextOutW(memory, 16, y + size / 4, &words);
                SelectObject(memory, previous);
                let _ = DeleteObject(font.into());
            }
            y += advance;
        }
    }

    /// Copy the page to the window with its row `offset` at the top,
    /// the rows above it following below, as a page scrolled round.
    unsafe fn paint(&self, dc: HDC, offset: i32) {
        let offset = offset.clamp(0, self.height);
        let below = self.height - offset;
        let _ = unsafe {
            BitBlt(
                dc,
                0,
                0,
                self.width,
                below,
                Some(self.memory),
                0,
                offset,
                SRCCOPY,
            )
        };
        if offset > 0 {
            let _ = unsafe {
                BitBlt(
                    dc,
                    0,
                    below,
                    self.width,
                    offset,
                    Some(self.memory),
                    0,
                    0,
                    SRCCOPY,
                )
            };
        }
    }
}
impl Drop for Text {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.memory);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}
