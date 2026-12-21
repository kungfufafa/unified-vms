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

#[cfg(unix)]
#[test]
fn shutdown_signals_exit_cleanly_and_rejected_browser_dsn_is_not_logged() {
    use std::net::{TcpListener, TcpStream};
    use std::process::Stdio;
    use std::thread;
    use std::time::{Duration, Instant};

    for signal in ["-TERM", "-INT"] {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = socket.local_addr().unwrap();
        drop(socket);
        let dir = std::env::temp_dir().join(format!("uvms-gateway-{}", uuid::Uuid::new_v4()));
        let mut gateway = Command::new("sh")
            .args([
                "-c",
                "trap '' HUP; exec \"$@\"",
                "gateway",
                env!("CARGO_BIN_EXE_unified-vms-gateway"),
            ])
            .args([
                "--listen",
                &address.to_string(),
                "--ephemeral-secrets",
                "--data-dir",
            ])
            .arg(&dir)
            .env(
                "SENTRY_BROWSER_DSN",
                "https://public:private-test-value@example.com/42",
            )
            .env_remove("SENTRY_DSN")
            .env_remove("VMS_TELEMETRY")
            .env_remove("DO_NOT_TRACK")
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let startup = Instant::now() + Duration::from_secs(5);
        let ready = loop {
            if TcpStream::connect(address).is_ok() {
                break true;
            }
            if Instant::now() >= startup || gateway.try_wait().unwrap().is_some() {
                break false;
            }
            thread::sleep(Duration::from_millis(20));
        };
        let hangup = Command::new("kill")
            .args(["-HUP", &gateway.id().to_string()])
            .status()
            .unwrap();
        thread::sleep(Duration::from_millis(400));
        let ignored_hangup = hangup.success() && gateway.try_wait().unwrap().is_none();
        let signaled = Command::new("kill")
            .args([signal, &gateway.id().to_string()])
            .status()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while gateway.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                gateway.kill().unwrap();
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let output = gateway.wait_with_output().unwrap();
        let _ = std::fs::remove_dir_all(dir);
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            ready && ignored_hangup && signaled.success() && output.status.success(),
            "{signal}: {stderr}"
        );
        assert!(stderr.contains("SENTRY_BROWSER_DSN rejected"), "{stderr}");
        assert!(!stderr.contains("private-test-value"), "{stderr}");
    }
}
