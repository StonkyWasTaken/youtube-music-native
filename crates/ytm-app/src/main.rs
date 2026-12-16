// Release builds on Windows are GUI apps without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod account;
mod app;
mod login;
mod plugins;
mod queue;
mod settings;
mod thumbs;
mod views;

slint::include_modules!();

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--login") {
        let profile = args.get(2).map(Into::into).unwrap_or_else(|| std::env::temp_dir().join("ytm-login"));
        std::process::exit(login::run_window(profile));
    }

    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().expect("tokio runtime");
    let ui = AppWindow::new().expect("create window");
    let app = app::App::new(&ui, runtime.handle().clone());
    app::APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    app.start(&ui);
    ui.run().expect("run UI");
    app.save_session();
    app::APP.with(|a| *a.borrow_mut() = None);
    drop(app);
    runtime.shutdown_timeout(std::time::Duration::from_millis(300));
}
