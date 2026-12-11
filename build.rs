fn main() {
    #[cfg(windows)]
    {
        if std::path::Path::new("logo.ico").exists() {
            let mut res = winresource::WindowsResource::new();
            res.set_icon("logo.ico");
            let _ = res.compile();
        }
    }
}
