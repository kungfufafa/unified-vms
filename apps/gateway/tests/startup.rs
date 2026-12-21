#![allow(clippy::unwrap_used)]

use std::process::Command;

#[test]
fn tls_certificate_and_key_must_be_supplied_together() {
    for flag in ["--tls-cert", "--tls-key"] {
        let output = Command::new(env!("CARGO_BIN_EXE_unified-vms-gateway"))
            .args([flag, "unused.pem"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("--tls-cert and --tls-key must be supplied together")
        );
    }
}
