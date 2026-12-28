fn main() {
    #[cfg(windows)]
    {
        const ICON: &str = "../../assets/chroma.ico";
        println!("cargo:rerun-if-changed={ICON}");
        winresource::WindowsResource::new()
            .set_icon(ICON)
            .set("FileDescription", "Chroma")
            .set("ProductName", "Chroma")
            .compile()
            .expect("could not embed the Windows app icon");
    }
}
