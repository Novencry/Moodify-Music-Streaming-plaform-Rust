fn main() {
    println!("cargo:rerun-if-changed=src/connect/wire.proto");
    protobuf_codegen::Codegen::new()
        .pure()
        .include("src/connect")
        .input("src/connect/wire.proto")
        .cargo_out_dir("connect")
        .run_from_script();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir");
    let icon = std::path::Path::new(&manifest)
        .join("../../assets/moodify.ico")
        .canonicalize()
        .expect("assets/moodify.ico");
    println!("cargo:rerun-if-changed={}", icon.display());

    let mut res = winresource::WindowsResource::new();
    res.set_language(0x0409);
    res.set_icon(icon.to_str().expect("icon path"));
    res.set("ProductName", "Moodify");
    res.set("FileDescription", "Moodify (combined)");
    res.set("OriginalFilename", "Moodify.exe");
    res.set("InternalName", "Moodify");
    res.set("CompanyName", "Moodify");
    res.set("LegalCopyright", "Copyright (c) 2026 Moodify / Moodify contributors");
    res.set("Comments", "Moodify combined - Moodify UI/engine with Moodify sources");
    res.compile().expect("compile Windows resources");
}
