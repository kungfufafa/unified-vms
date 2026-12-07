fn main() {
    println!("cargo:rerun-if-changed=unified-vms.rc");
    // Baked into the binary by `telemetry.rs` through `option_env!`.
    println!("cargo:rerun-if-env-changed=SENTRY_DSN");
    println!("cargo:rerun-if-env-changed=VMS_RELEASE");
    println!("cargo:rerun-if-changed=../../packaging/icons/unified-vms.ico");
    // GPUI loads the window and taskbar icon from resource ID 1 of the executable.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("unified-vms.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("compile Windows icon resource");
    }
}
