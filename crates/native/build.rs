fn main() {
    #[cfg(windows)]
    {
        windows_reactor_setup::as_self_contained();
        println!("cargo:rerun-if-changed=app.rc");
        println!("cargo:rerun-if-changed=../../assets/chroma.ico");
        let version = env!("CARGO_PKG_VERSION");
        let numbers = [
            env!("CARGO_PKG_VERSION_MAJOR"),
            env!("CARGO_PKG_VERSION_MINOR"),
            env!("CARGO_PKG_VERSION_PATCH"),
            "0",
        ]
        .join(",");
        embed_resource::compile(
            "app.rc",
            [
                format!("VERSION_NUMBERS={numbers}"),
                format!("VERSION_TEXT=\"{version}\""),
            ],
        )
        .manifest_required()
        .expect("embedding the application icon and version");
    }
}
