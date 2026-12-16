fn main() {
    slint_build::compile("ui/app.slint").expect("compile Slint UI");

    // Give the Windows executable its icon and version details.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "YouTube Music Native");
        res.set("FileDescription", "YouTube Music Native");
        if let Err(error) = res.compile() {
            println!("cargo:warning=could not embed the Windows icon: {error}");
        }
    }
}
