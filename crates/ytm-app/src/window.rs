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

pub fn single_instance() -> Instance {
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
