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

#[tokio::test]
async fn cli_api_key_list_and_rotate() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("list-rotate.sqlite");
    let db_arg = db.to_str().expect("utf8 path");
    let tenant: TenantId = "00000000-0000-0000-0000-0000000000d1"
        .parse()
        .expect("tenant");
    let tenant_arg = tenant.to_string();

    let run = |args: Vec<String>| {
        Command::new(env!("CARGO_BIN_EXE_bookingd"))
            .args(args)
            .output()
            .expect("run bookingd")
    };

    let created = run(vec![
        "api-key".into(),
        "create".into(),
        "--database".into(),
        db_arg.into(),
        "--tenant".into(),
        tenant_arg.clone(),
        "--label".into(),
        "primary".into(),
    ]);
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let created_out = String::from_utf8(created.stdout).expect("utf8");
    let old_id = created_out
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(3))
        .and_then(|part| part.strip_prefix("id="))
        .expect("created key id")
        .to_owned();
    let old_token = created_out
        .lines()
        .nth(1)
        .and_then(|line| line.strip_prefix("token (shown once, store it securely): "))
        .expect("created token")
        .to_owned();

    // List shows the key as active with its label and no revoked timestamp.
    let listed = run(vec![
        "api-key".into(),
        "list".into(),
        "--database".into(),
        db_arg.into(),
        "--tenant".into(),
        tenant_arg.clone(),
    ]);
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let listed_out = String::from_utf8(listed.stdout).expect("utf8");
    let listed_lines: Vec<&str> = listed_out.lines().collect();
    assert_eq!(listed_lines.len(), 1, "{listed_out}");
    assert!(listed_lines[0].contains(&old_id), "{listed_out}");
    assert!(listed_lines[0].contains(" active "), "{listed_out}");
    assert!(listed_lines[0].contains("revoked=-"), "{listed_out}");
    assert!(listed_lines[0].contains("label=primary"), "{listed_out}");
    assert!(
        !listed_out.contains(&old_token),
        "list must never print tokens"
    );

    // Rotate revokes the old key and prints the new token once.
    let rotated = run(vec![
        "api-key".into(),
        "rotate".into(),
        "--database".into(),
        db_arg.into(),
        "--tenant".into(),
        tenant_arg.clone(),
        "--id".into(),
        old_id.clone(),
        "--label".into(),
        "rotated".into(),
    ]);
    assert!(
        rotated.status.success(),
        "{}",
        String::from_utf8_lossy(&rotated.stderr)
    );
    let rotated_out = String::from_utf8(rotated.stdout).expect("utf8");
    let rotated_lines: Vec<&str> = rotated_out.lines().collect();
    assert_eq!(rotated_lines.len(), 2, "{rotated_out}");
    assert!(
        rotated_lines[0].starts_with(&format!(
            "rotated API key: revoked id={old_id} created API key id="
        )),
        "{rotated_out}"
    );
    let new_id = rotated_lines[0]
        .split_whitespace()
        .nth(8)
        .and_then(|part| part.strip_prefix("id="))
        .expect("new key id")
        .to_owned();
    assert_ne!(new_id, old_id);
    let new_token = rotated_lines[1]
        .strip_prefix("token (shown once, store it securely): ")
        .expect("new token line")
        .to_owned();
    assert_ne!(new_token, old_token);

    let backend = Backend::connect(db_arg).await.expect("connect");
    assert_eq!(
        backend
            .lookup_api_key(&old_token)
            .await
            .expect("lookup old"),
        None
    );
    assert_eq!(
        backend
            .lookup_api_key(&new_token)
            .await
            .expect("lookup new"),
        Some(tenant)
    );

    let listed_after = run(vec![
        "api-key".into(),
        "list".into(),
        "--database".into(),
        db_arg.into(),
        "--tenant".into(),
        tenant_arg.clone(),
    ]);
    assert!(
        listed_after.status.success(),
        "{}",
        String::from_utf8_lossy(&listed_after.stderr)
    );
    let listed_after_out = String::from_utf8(listed_after.stdout).expect("utf8");
    let after_lines: Vec<&str> = listed_after_out.lines().collect();
    assert_eq!(after_lines.len(), 2, "{listed_after_out}");
    assert!(
        after_lines
            .iter()
            .any(|line| line.contains(&old_id) && line.contains(" revoked ")),
        "{listed_after_out}"
    );
    assert!(
        after_lines.iter().any(|line| line.contains(&new_id)
            && line.contains(" active ")
            && line.contains("label=rotated")),
        "{listed_after_out}"
    );

    // Rotating an already-revoked key (or an unknown id) fails without creating a key.
    for id in [old_id.as_str(), "00000000-0000-0000-0000-0000000000d2"] {
        let failed = run(vec![
            "api-key".into(),
            "rotate".into(),
            "--database".into(),
            db_arg.into(),
            "--tenant".into(),
            tenant_arg.clone(),
            "--id".into(),
            id.into(),
        ]);
        assert!(!failed.status.success(), "rotate {id} should fail");
    }
    let final_list = backend.list_api_keys(tenant).await.expect("list backend");
    assert_eq!(final_list.len(), 2, "failed rotations must not create keys");
    drop(backend);
}
