use booking_core::TenantId;
use booking_http::Backend;
use std::process::Command;
use tempfile::TempDir;

#[test]
fn cli_reports_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_bookingd"))
        .arg("--version")
        .output()
        .expect("run bookingd --version");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(stdout.contains("bookingd"), "{stdout}");
}

#[test]
fn cli_serve_help_lists_runtime_controls() {
    let output = Command::new(env!("CARGO_BIN_EXE_bookingd"))
        .args(["serve", "--help"])
        .output()
        .expect("run bookingd serve --help");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    for flag in [
        "--rate-limit-rps",
        "--rate-limit-burst",
        "--max-query-range-ms",
        "--max-allocation-duration-ms",
        "--max-hold-ttl-ms",
        "--default-hold-ttl-ms",
        "--max-allocations",
        "--max-slot-limit",
        "--max-availability-batch",
        "--max-page-size",
        "--log-format",
    ] {
        assert!(stdout.contains(flag), "missing {flag} in:\n{stdout}");
    }
}

#[tokio::test]
async fn cli_api_key_create_persists_only_a_hashed_key() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("cli.sqlite");
    let tenant: TenantId = "00000000-0000-0000-0000-0000000000c1"
        .parse()
        .expect("tenant");
    let output = Command::new(env!("CARGO_BIN_EXE_bookingd"))
        .args([
            "api-key",
            "create",
            "--database",
            db.to_str().expect("utf8 path"),
            "--tenant",
            &tenant.to_string(),
            "--label",
            "cli-test",
        ])
        .output()
        .expect("run bookingd api-key create");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "stdout: {stdout}");
    assert!(lines[0].starts_with("created API key id="), "{stdout}");
    let token = lines[1]
        .strip_prefix("token (shown once, store it securely): ")
        .expect("token line");
    assert!(token.starts_with("bk_"));
    assert_eq!(token.len(), 3 + 64);

    let backend = Backend::connect(db.to_str().expect("utf8 path"))
        .await
        .expect("connect");
    assert_eq!(
        backend.lookup_api_key(token).await.expect("lookup"),
        Some(tenant)
    );
    assert_eq!(
        backend
            .lookup_api_key("bk_wrong")
            .await
            .expect("lookup wrong"),
        None
    );

    // Revoke through the CLI: the token stops authenticating immediately.
    let key_id = lines[0]
        .split_whitespace()
        .nth(3)
        .and_then(|part| part.strip_prefix("id="))
        .expect("key id in output");
    let revoke = Command::new(env!("CARGO_BIN_EXE_bookingd"))
        .args([
            "api-key",
            "revoke",
            "--database",
            db.to_str().expect("utf8 path"),
            "--tenant",
            &tenant.to_string(),
            "--id",
            key_id,
        ])
        .output()
        .expect("run bookingd api-key revoke");
    assert!(
        revoke.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&revoke.stderr)
    );
    let revoke_stdout = String::from_utf8(revoke.stdout).expect("utf8");
    assert!(
        revoke_stdout.contains("revoked API key id="),
        "{revoke_stdout}"
    );
    assert_eq!(backend.lookup_api_key(token).await.expect("lookup"), None);

    // Revoking again fails (already revoked) and so does a wrong tenant id.
    for (tenant_arg, id_arg) in [
        (tenant.to_string(), key_id.to_string()),
        (
            "00000000-0000-0000-0000-0000000000c2".to_string(),
            "00000000-0000-0000-0000-0000000000c3".to_string(),
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_bookingd"))
            .args([
                "api-key",
                "revoke",
                "--database",
                db.to_str().expect("utf8 path"),
                "--tenant",
                &tenant_arg,
                "--id",
                &id_arg,
            ])
            .output()
            .expect("run bookingd api-key revoke failure case");
        assert!(!output.status.success());
    }
    drop(backend);

    // Neither the database file nor its WAL sidecars may contain the plaintext token.
    for entry in std::fs::read_dir(dir.path()).expect("read dir") {
        let entry = entry.expect("dir entry");
        if entry.file_type().expect("file type").is_file() {
            let bytes = std::fs::read(entry.path()).expect("read file");
            assert!(
                !bytes
                    .windows(token.len())
                    .any(|window| window == token.as_bytes()),
                "plaintext API key found in {}",
                entry.path().display()
            );
        }
    }
}

#[test]
fn cli_sweep_runs_on_an_empty_database() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("sweep.sqlite");
    let output = Command::new(env!("CARGO_BIN_EXE_bookingd"))
        .args([
            "sweep",
            "--database",
            db.to_str().expect("utf8 path"),
            "--outbox-retention-days",
            "30",
        ])
        .output()
        .expect("run bookingd sweep");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(
        stdout.contains("sweep complete: idempotency_keys_deleted=0 outbox_events_deleted=0"),
        "stdout: {stdout}"
    );
}
