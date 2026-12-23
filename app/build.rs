fn main() -> std::io::Result<()> {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=assets/nearby-support.ico");
        winresource::WindowsResource::new()
            .set_icon("assets/nearby-support.ico")
            .set("FileDescription", "Nearby Support")
            .compile()?;
    }
    Ok(())
}
