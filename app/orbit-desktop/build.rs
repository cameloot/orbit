// Compiles the Slint interface with its English catalog bundled, and embeds the icon and version info into the Windows executable (never failing the build over the icon).
fn main() {
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent-dark".into())
        .with_bundled_translations("translations")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    println!("cargo:rerun-if-changed=translations");
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint UI compilation failed");

    println!("cargo:rerun-if-changed=assets/orbit.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/orbit.ico").set("ProductName", "Orbit").set("FileDescription", "Orbit");
        if let Err(e) = res.compile() {
            println!("cargo:warning=executable icon not embedded: {e}");
        }
    }
}
