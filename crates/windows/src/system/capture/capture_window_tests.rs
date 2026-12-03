use agent_desktop_core::ErrorCode;

#[test]
fn printwindow_access_denied_maps_to_perm_denied() {
    unsafe { windows_sys::Win32::Foundation::SetLastError(5) };
    let error = super::win32_last_error("PrintWindow failed");
    assert_eq!(error.code, ErrorCode::PermDenied);
    assert!(
        error
            .platform_detail
            .as_deref()
            .is_some_and(|detail| detail.contains("0x80070005"))
    );
}

#[test]
fn oversized_dimensions_are_rejected_while_ordinary_dimensions_are_accepted() {
    let oversized = crate::system::capture::gdi_surface::reject_oversized_capture(23171, 23171)
        .expect_err("a window whose pixel byte count overflows i32 must be refused");
    assert_eq!(oversized.code, ErrorCode::InvalidArgs);

    crate::system::capture::gdi_surface::reject_oversized_capture(1920, 1080)
        .expect("an ordinary window size must still be accepted");
}

/// `PrintWindow` and `GetDIBits` carry no alpha either, so the window read
/// path must also hand the encoder opaque pixels with the painted colour.
#[test]
fn gdi_painted_window_surface_reads_back_opaque() {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect};

    let surface =
        super::CaptureSurface::create(4, 4).expect("the test host must allocate a bitmap");
    let brush = unsafe { CreateSolidBrush(0x0056_3412) };
    assert!(!brush.is_null(), "the test host must create a solid brush");
    let area = RECT {
        left: 0,
        top: 0,
        right: 4,
        bottom: 4,
    };
    let filled = unsafe { FillRect(surface.dc_pair.memory_dc, &area, brush) };
    unsafe { DeleteObject(brush) };
    assert_ne!(filled, 0, "FillRect must paint the compatible bitmap");

    let pixels = surface.read_bgra().expect("read back the painted surface");
    assert_eq!(pixels.len(), 4 * 4 * 4);
    for pixel in pixels.chunks_exact(4) {
        assert_eq!(pixel, [0x56, 0x34, 0x12, 0xff]);
    }
}

/// A visible, topmost popup painted with one colour by its class brush, for as long as it is held.
struct PaintedWindow(windows_sys::Win32::Foundation::HWND);

impl PaintedWindow {
    fn show(colour: u32, (left, top, width, height): (i32, i32, i32, i32)) -> Self {
        use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, UpdateWindow};
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow,
            WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        };

        let class: Vec<u16> = format!("agent-desktop-capture-{colour:06x}\0")
            .encode_utf16()
            .collect();
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        let registration = WNDCLASSW {
            lpfnWndProc: Some(DefWindowProcW),
            hInstance: instance,
            hbrBackground: unsafe { CreateSolidBrush(colour) },
            lpszClassName: class.as_ptr(),
            ..unsafe { std::mem::zeroed() }
        };
        unsafe { RegisterClassW(&registration) };
        let window = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class.as_ptr(),
                class.as_ptr(),
                WS_POPUP,
                left,
                top,
                width,
                height,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            )
        };
        assert!(!window.is_null(), "the test host must create a window");
        unsafe {
            ShowWindow(window, SW_SHOWNOACTIVATE);
            UpdateWindow(window);
        }
        pump_for(std::time::Duration::from_millis(300));
        unsafe { windows_sys::Win32::Graphics::Dwm::DwmFlush() };
        Self(window)
    }
}

impl Drop for PaintedWindow {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0) };
    }
}

fn pump_for(duration: std::time::Duration) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };
    let until = std::time::Instant::now() + duration;
    while std::time::Instant::now() < until {
        let mut message: MSG = unsafe { std::mem::zeroed() };
        while unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn centre_pixel(image: &agent_desktop_core::ImageBuffer) -> [u8; 4] {
    let (pixels, width, height) =
        super::super::png_codec::decode_png_to_bgra(&image.data, deadline(10_000))
            .expect("decode the capture");
    let at = ((height / 2 * width + width / 2) * 4) as usize;
    [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
}

use crate::system::test_support::test_time::deadline;

/// Polls the screen at `rect` until it shows `colour` at its centre, as a window shown over it is
/// presented; a runner's desktop may take a moment.
fn wait_for_screen(rect: agent_desktop_core::Rect, colour: [u8; 4]) -> [u8; 4] {
    let mut seen = [0; 4];
    for _ in 0..50 {
        let shown =
            super::super::capture_display::capture_display_bounds(rect, 1.0, deadline(10_000))
                .expect("capture the screen there");
        seen = centre_pixel(&shown);
        if seen == colour {
            break;
        }
        pump_for(std::time::Duration::from_millis(100));
    }
    seen
}

/// Without DWM composition `PrintWindow` returns only what a window repaints on request, so a
/// window is read from the screen at its rectangle instead, with whatever the screen shows there: a
/// window over it included, which `PrintWindow` would never show.
#[test]
fn a_window_without_dwm_composition_is_read_from_the_screen_at_its_rectangle() {
    crate::system::test_support::apartment::bootstrap();
    let display =
        crate::system::display::display_at(0, deadline(10_000)).expect("the primary display");
    let (left, top) = (
        display.bounds.x as i32 + display.bounds.width as i32 / 2 - 60,
        display.bounds.y as i32 + display.bounds.height as i32 / 2 - 40,
    );
    let window = PaintedWindow::show(0x0056_3412, (left, top, 120, 80));
    let over = PaintedWindow::show(0x00ab_cdef, (left + 40, top + 20, 40, 40));
    let rect = agent_desktop_core::Rect {
        x: f64::from(left),
        y: f64::from(top),
        width: 120.0,
        height: 80.0,
    };
    let shown = wait_for_screen(rect, [0xab, 0xcd, 0xef, 0xff]);
    if shown != [0xab, 0xcd, 0xef, 0xff] {
        eprintln!(
            "skipped: this host's screen never showed the test's window (it shows {shown:?}), so a \
             capture from the screen can't be told apart"
        );
        return;
    }
    let from_screen = super::test_hooks::with_composition(false, || {
        super::capture_window(window.0, 1.0, deadline(10_000))
    })
    .expect("capture the window from the screen");
    assert_eq!((from_screen.width, from_screen.height), (120, 80));
    assert_eq!(centre_pixel(&from_screen), [0xab, 0xcd, 0xef, 0xff]);

    let printed = super::test_hooks::with_composition(true, || {
        super::capture_window(window.0, 1.0, deadline(10_000))
    })
    .expect("capture the window with PrintWindow");
    assert_eq!((printed.width, printed.height), (120, 80));
    assert_eq!(centre_pixel(&printed), [0x56, 0x34, 0x12, 0xff]);
    drop(over);
}
