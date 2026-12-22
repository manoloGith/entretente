fn main() {
    let conf = slint_build::CompilerConfiguration::new()
        .with_style("fluent-dark".into())
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/app.slint", conf).unwrap();
    #[cfg(windows)]
    {
        let mut r = winresource::WindowsResource::new();
        r.set_icon("ui/icono.ico");
        r.compile().ok();
    }
}
