// Compiles the app's Slint interface for the offscreen preview, with the app's English catalog copied under this crate's name (Slint looks catalogs up by package name).
fn main() {
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("translations");
    let dir = out.join("en").join("LC_MESSAGES");
    std::fs::create_dir_all(&dir).unwrap();
    let po = "../../app/orbit-desktop/translations/en/LC_MESSAGES/orbit-desktop.po";
    std::fs::copy(po, dir.join("orbit-ui-preview.po")).unwrap();
    println!("cargo:rerun-if-changed={po}");
    let config = slint_build::CompilerConfiguration::new()
        .embed_resources(slint_build::EmbedResourcesKind::EmbedForSoftwareRenderer)
        .with_style("fluent-dark".into())
        .with_bundled_translations(out)
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("../../app/orbit-desktop/ui/app.slint", config)
        .expect("Slint UI compilation failed");
}
