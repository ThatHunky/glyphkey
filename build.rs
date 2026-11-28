fn main() {
    // Compiles glyphkey.rc (the icons) into the executable.
    println!("cargo:rerun-if-changed=glyphkey.rc");
    println!("cargo:rerun-if-changed=assets");
    embed_resource::compile("glyphkey.rc", embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
