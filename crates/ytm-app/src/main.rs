// Release builds on Windows are GUI apps without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod account;
mod app;
mod log;
mod login;
mod plugins;
mod queue;
mod settings;
mod sync;
mod thumbs;
mod update;
mod views;
mod window;

slint::include_modules!();

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--login") {
        let profile = args.get(2).map(Into::into).unwrap_or_else(|| std::env::temp_dir().join("ytm-login"));
        std::process::exit(login::run_window(profile));
    }

    update::init();
    let after_update = args.get(1).map(String::as_str) == Some(update::AFTER_UPDATE);
    let listener = match window::single_instance(after_update) {
        window::Instance::First(listener) => listener,
        window::Instance::Other => return,
    };

    log::init(&settings::Paths::new().data.join("app.log"));

    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().expect("tokio runtime");
    let ui = AppWindow::new().expect("create window");
    let app = app::App::new(&ui, runtime.handle().clone());
    app::APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    let (width, height, maximized) = app.window_state();
    window::restore(&ui, width, height, maximized);
    window::install(&ui);
    if let Some(listener) = listener {
        window::listen(listener, ui.as_weak());
    }
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.window().on_close_requested(move || {
            if let Some(ui) = weak.upgrade() {
                let (w, h, max) = window::state(&ui);
                app.remember_window(w, h, max);
            }
            slint::CloseRequestResponse::HideWindow
        });
    }
    app.start(&ui);
    let _watchdog = log::watch_ui();
    ui.run().expect("run UI");
    log!("closed");
    app.save_session();
    app::APP.with(|a| *a.borrow_mut() = None);
    drop(app);
    runtime.shutdown_timeout(std::time::Duration::from_millis(300));
    update::relaunch_if_requested();
}
