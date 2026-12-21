fn main() {
    println!("cargo:rerun-if-changed=src/voice.m");
    cc::Build::new()
        .file("src/voice.m")
        .flag("-fobjc-arc")
        .flag("-fblocks")
        .compile("voice");
    for framework in ["AVFAudio", "Foundation"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
