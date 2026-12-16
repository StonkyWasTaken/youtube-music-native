//! Google sign-in. Runs in its own process (`--login`) because the web view
//! needs its own event loop. It opens Google's sign-in page and, once the
//! browser lands on music.youtube.com, prints that site's cookies and exits.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const START: &str = "https://accounts.google.com/ServiceLogin?ltmpl=music&service=youtube&passive=true&continue=https%3A%2F%2Fwww.youtube.com%2Fsignin%3Faction_handle_signin%3Dtrue%26app%3Ddesktop%26next%3Dhttps%253A%252F%252Fmusic.youtube.com%252F";
const MARKER: &str = "YTM-COOKIES:";

/// Entry point of the `--login` process.
pub fn run_window(profile: PathBuf) -> i32 {
    use tao::event::{Event, StartCause, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoop};
    use tao::window::WindowBuilder;
    use wry::{WebContext, WebViewBuilder};

    let event_loop = EventLoop::new();
    let window = match WindowBuilder::new()
        .with_title("Sign in – YouTube Music")
        .with_inner_size(tao::dpi::LogicalSize::new(500.0, 760.0))
        .build(&event_loop)
    {
        Ok(w) => w,
        Err(e) => {
            eprintln!("cannot open window: {e}");
            return 2;
        }
    };
    let mut context = WebContext::new(Some(profile));
    let builder = WebViewBuilder::new_with_web_context(&mut context).with_url(START);
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    let webview = builder.build(&window);
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        builder.build_gtk(window.default_vbox().expect("tao window has a vbox"))
    };
    let webview = match webview {
        Ok(w) => w,
        Err(e) => {
            eprintln!("cannot open web view: {e}");
            return 2;
        }
    };
    let mut next_check = Instant::now() + Duration::from_millis(800);
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(next_check);
        match event {
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                next_check = Instant::now() + Duration::from_millis(800);
                *control_flow = ControlFlow::WaitUntil(next_check);
                let on_music = webview.url().map(|u| u.starts_with("https://music.youtube.com")).unwrap_or(false);
                if on_music {
                    if let Ok(cookies) = webview.cookies_for_url("https://music.youtube.com") {
                        let header = cookies.iter().map(|c| format!("{}={}", c.name(), c.value())).collect::<Vec<_>>().join("; ");
                        if ytm_core::Cookies::parse(&header).is_ok() {
                            println!("{MARKER}{header}");
                            *control_flow = ControlFlow::ExitWithCode(0);
                        }
                    }
                }
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => *control_flow = ControlFlow::ExitWithCode(1),
            _ => {}
        }
    })
}

/// Starts the sign-in process and waits for it. Returns the cookie header,
/// or `None` if the window was closed.
pub async fn sign_in(profile: &Path) -> Result<Option<String>, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = tokio::process::Command::new(exe);
    command.arg("--login").arg(profile).stdout(std::process::Stdio::piped()).kill_on_drop(true);
    let output = command.output().await.map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    match stdout.lines().find_map(|l| l.strip_prefix(MARKER)) {
        Some(header) => Ok(Some(header.trim().to_owned())),
        None if output.status.code() == Some(2) => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
        None => Ok(None),
    }
}
