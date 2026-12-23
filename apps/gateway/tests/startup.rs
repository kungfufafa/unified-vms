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

#[test]
fn site_link_listener_refuses_an_address_off_this_machine() {
    let output = Command::new(env!("CARGO_BIN_EXE_unified-vms-gateway"))
        .args(["--site-link-listen", "0.0.0.0:8090"])
        .env_remove("VMS_SITELINK_LISTEN")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("the Site Link listener needs a loopback address")
    );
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

#[cfg(unix)]
#[test]
fn shutdown_signals_exit_while_sentry_ingest_stalls() {
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::process::Child;
    use std::thread;
    use std::time::{Duration, Instant};

    struct GatewayProcess(Child, PathBuf);
    impl Drop for GatewayProcess {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    for signal in ["-TERM", "-INT"] {
        let ingest = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let reserved = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = reserved.local_addr().unwrap();
        drop(reserved);
        let dir = std::env::temp_dir().join(format!("uvms-gateway-{}", uuid::Uuid::new_v4()));
        let gateway = Command::new(env!("CARGO_BIN_EXE_unified-vms-gateway"))
            .args([
                "--listen",
                &address.to_string(),
                "--ephemeral-secrets",
                "--data-dir",
            ])
            .arg(&dir)
            .env(
                "SENTRY_DSN",
                format!("http://testkey@{}/1", ingest.server_addr()),
            )
            .env_remove("SENTRY_BROWSER_DSN")
            .env_remove("VMS_TELEMETRY")
            .env_remove("DO_NOT_TRACK")
            .env_remove("HTTP_PROXY")
            .env_remove("http_proxy")
            .spawn()
            .unwrap();
        let mut gateway = GatewayProcess(gateway, dir);
        let ready = Instant::now() + Duration::from_secs(5);
        while TcpStream::connect(address).is_err() {
            assert!(Instant::now() < ready, "gateway did not start");
            assert!(gateway.0.try_wait().unwrap().is_none());
            thread::sleep(Duration::from_millis(20));
        }

        rusqlite::Connection::open(gateway.1.join("vms.sqlite3"))
            .unwrap()
            .execute("ALTER TABLE users RENAME TO unavailable_users", [])
            .unwrap();
        let client = ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(5)))
            .http_status_as_error(false)
            .build()
            .new_agent();
        let response = client
            .get(format!("http://{address}/api/health"))
            .call()
            .unwrap();
        assert_eq!(response.status(), 500);
        let mut request = ingest
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert!(request.url().starts_with("/api/1/envelope/"));
        let mut envelope = String::new();
        request.as_reader().read_to_string(&mut envelope).unwrap();
        assert!(envelope.contains("Gateway HTTP server error"));

        let started = Instant::now();
        assert!(
            Command::new("kill")
                .args([signal, &gateway.0.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        let status = loop {
            if let Some(status) = gateway.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "{signal}: gateway hung while the ingest withheld its response"
            );
            thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "{signal}: {status}");
        assert!(started.elapsed() < Duration::from_secs(3));
        println!(
            "{signal}: gateway exited after {:?} while the ingest held the response",
            started.elapsed()
        );
        drop(request);
    }
}
