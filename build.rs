use std::path::Path;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_slint_ui)");
    println!("cargo:rerun-if-changed=ui");
    println!("cargo:rerun-if-changed=ui/app.slint");
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    println!("cargo:rerun-if-changed=assets/brand");
    println!("cargo:rerun-if-changed=assets/icons");

    if Path::new("ui/app.slint").exists() {
        slint_build::compile("ui/app.slint").expect("failed to compile ui/app.slint");
        println!("cargo:rustc-cfg=has_slint_ui");
    }

    // Each of these serves one plugin. Loading them on first use keeps them out of the memory
    // and start time of every other run.
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc") {
        for library in ["dnsapi.dll", "iphlpapi.dll", "powrprof.dll", "wlanapi.dll"] {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{library}");
        }
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }

    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_resource::compile("assets/app.rc", embed_resource::NONE)
            .manifest_optional()
            .unwrap();
    }
}
