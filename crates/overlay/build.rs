fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/icon.ico");
        winresource::WindowsResource::new()
            .set_icon("assets/icon.ico")
            .set("FileDescription", "Chroma")
            .set("ProductName", "Chroma")
            .compile()
            .expect("could not embed the Windows app icon");
    }
}
