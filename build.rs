fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/fototridic.ico");
        if std::path::Path::new("assets/fototridic.ico").exists() {
            let mut res = winresource::WindowsResource::new();
            res.set_icon("assets/fototridic.ico");
            let _ = res.compile();
        }
    }
}
