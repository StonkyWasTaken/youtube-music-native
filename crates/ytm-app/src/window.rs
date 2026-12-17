//! Main window helpers: one running copy of the app, and the window's size
//! and maximized state kept between runs.

use crate::AppWindow;
use slint::ComponentHandle;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::time::Duration;

const PORT: u16 = 26540;
const SHOW: &[u8] = b"youtube-music-native:show";

pub enum Instance {
    /// This is the first copy. It holds the listener when the port was free.
    First(Option<TcpListener>),
    /// Another copy is running and was asked to show its window.
    Other,
}

/// With `after_update`, the copy that started this one is still shutting
/// down, so this waits up to ten seconds for the port instead of asking it
/// to show its window.
pub fn single_instance(after_update: bool) -> Instance {
    if after_update {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, PORT)) {
                return Instance::First(Some(listener));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    match TcpListener::bind((Ipv4Addr::LOCALHOST, PORT)) {
        Ok(listener) => Instance::First(Some(listener)),
        Err(_) => {
            // The port is taken: by a running copy, or by some other program.
            let asked = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, PORT).into(), Duration::from_millis(500))
                .and_then(|mut stream| stream.write_all(SHOW))
                .is_ok();
            if asked {
                Instance::Other
            } else {
                Instance::First(None)
            }
        }
    }
}

/// Brings the window to the front whenever another copy starts.
pub fn listen(listener: TcpListener, ui: slint::Weak<AppWindow>) {
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
            let mut buffer = [0u8; 64];
            let n = stream.read(&mut buffer).unwrap_or(0);
            if &buffer[..n] != SHOW {
                continue;
            }
            let ui = ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    show(&ui);
                }
            });
        }
    });
}

fn show(ui: &AppWindow) {
    use slint::winit_030::WinitWindowAccessor;
    let window = ui.window();
    let _ = window.show();
    window.set_minimized(false);
    window.with_winit_window(|w| w.focus_window());
}

/// Size (logical pixels) and maximized state to start with.
pub fn restore(ui: &AppWindow, width: f32, height: f32, maximized: bool) {
    if width >= 400.0 && height >= 300.0 {
        ui.window().set_size(slint::LogicalSize::new(width, height));
    }
    if maximized {
        ui.window().set_maximized(true);
    }
}

/// The current size and maximized state, to save.
pub fn state(ui: &AppWindow) -> (f32, f32, bool) {
    let window = ui.window();
    let size = window.size().to_logical(window.scale_factor());
    (size.width, size.height, window.is_maximized())
}

/// Wires the app's own title bar: moving, resizing and the window buttons.
pub fn install(ui: &AppWindow) {
    use crate::{Actions, Store};
    use slint::winit_030::{winit::window::ResizeDirection, WinitWindowAccessor};
    use std::cell::Cell;
    use std::time::Instant;

    let actions = ui.global::<Actions>();
    let weak = ui.as_weak();
    let last_press: Cell<Option<Instant>> = Cell::new(None);
    actions.on_window_drag(move || {
        let Some(ui) = weak.upgrade() else { return };
        // A second press soon after the first is a double click: maximize.
        let double = last_press.get().is_some_and(|t| t.elapsed() < Duration::from_millis(450));
        if double {
            last_press.set(None);
            toggle_maximized(&ui);
        } else {
            last_press.set(Some(Instant::now()));
            ui.window().with_winit_window(|w| w.drag_window());
        }
    });
    let weak = ui.as_weak();
    actions.on_window_minimize(move || {
        if let Some(ui) = weak.upgrade() {
            ui.window().set_minimized(true);
        }
    });
    let weak = ui.as_weak();
    actions.on_window_maximize(move || {
        if let Some(ui) = weak.upgrade() {
            toggle_maximized(&ui);
        }
    });
    let weak = ui.as_weak();
    actions.on_window_close(move || {
        if let Some(ui) = weak.upgrade() {
            // Goes through close_requested, which saves the window state.
            ui.window().dispatch_event(slint::platform::WindowEvent::CloseRequested);
        }
    });
    let weak = ui.as_weak();
    actions.on_window_resize(move |direction| {
        let Some(ui) = weak.upgrade() else { return };
        let direction = match direction.as_str() {
            "n" => ResizeDirection::North,
            "s" => ResizeDirection::South,
            "e" => ResizeDirection::East,
            "w" => ResizeDirection::West,
            "ne" => ResizeDirection::NorthEast,
            "nw" => ResizeDirection::NorthWest,
            "se" => ResizeDirection::SouthEast,
            _ => ResizeDirection::SouthWest,
        };
        ui.window().with_winit_window(|w| w.drag_resize_window(direction));
    });
    let weak = ui.as_weak();
    actions.on_window_changed(move || {
        if let Some(ui) = weak.upgrade() {
            let maximized = ui.window().is_maximized();
            let store = ui.global::<Store>();
            if store.get_maximized() != maximized {
                store.set_maximized(maximized);
            }
        }
    });
    decorate(ui.as_weak(), 0);
}

fn toggle_maximized(ui: &AppWindow) {
    let window = ui.window();
    window.set_maximized(!window.is_maximized());
}

/// On Windows, gives the frameless window its shadow and rounded corners.
/// The native window only exists once the event loop runs, so this retries.
fn decorate(ui: slint::Weak<AppWindow>, attempt: u32) {
    use slint::winit_030::WinitWindowAccessor;
    let Some(window) = ui.upgrade() else { return };
    if !window.window().has_winit_window() {
        if attempt < 50 {
            slint::Timer::single_shot(Duration::from_millis(100), move || decorate(ui, attempt + 1));
        }
        return;
    }
    window.window().with_winit_window(|w| {
        #[cfg(windows)]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            use slint::winit_030::winit::platform::windows::WindowExtWindows;
            w.set_undecorated_shadow(true);
            if let Ok(handle) = w.window_handle() {
                if let RawWindowHandle::Win32(h) = handle.as_raw() {
                    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
                    let preference = DWMWCP_ROUND;
                    // Windows 10 ignores this; Windows 11 rounds the corners.
                    unsafe {
                        DwmSetWindowAttribute(
                            h.hwnd.get() as _,
                            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                            &preference as *const _ as *const _,
                            std::mem::size_of_val(&preference) as u32,
                        );
                    }
                }
            }
        }
        #[cfg(not(windows))]
        let _ = w;
    });
}
