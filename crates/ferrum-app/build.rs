fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    // Иконка .exe (ярлык, панель задач, проводник) — только при сборке под Windows.
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Ferrum Launcher");
        res.set("FileDescription", "Ferrum Launcher");
        if let Err(e) = res.compile() {
            println!("cargo:warning=иконка .exe не встроена: {e}");
        }
    }
}
