//! Security and behavioral tests for `cockpitd` file containment and Tailscale auth.

use std::fs;
use std::path::PathBuf;

use axum::http::{HeaderMap, HeaderValue, StatusCode};
use cockpit_core::{CockpitState, PluginId, PluginSlot, PluginState};
use cockpit_session::AtomicStateStore;
use cockpit_testing::MockSessionRuntime;
use cockpitd::api::{check_channel_auth, check_same_origin, check_tailscale_auth};
use cockpitd::files::{
    create_directory, create_directory_multi, create_file, create_file_multi, delete_path,
    delete_path_multi, list_directory, list_directory_multi, read_file_view, read_file_view_multi,
    rename_path, rename_path_multi, write_file_atomic, FileApiError,
};
use cockpitd::lan::{
    ensure_lan_tls_acceptor, load_lan_auth, parse_default_gateway_mac, save_lan_password,
    sign_lan_session_cookie, verify_lan_password, verify_lan_session_cookie,
};
use cockpitd::plugins::{
    discover_plugins_in_dir, load_remote_allowed_user_from_dir, parse_unit_metadata,
    read_status_file, save_remote_allowed_user_to_dir,
};
use cockpitd::state::{AppState, AuthConfig, IngressChannel};
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!("cockpit-api-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn file_api_blocks_path_traversal_and_reads_with_blake3_etag(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    fs::create_dir_all(dir.0.join(".git"))?;
    fs::write(dir.0.join(".git").join("HEAD"), b"ref: refs/heads/main")?;
    fs::write(dir.0.join("hello.md"), b"# Hello Cockpit\n")?;

    // Directory listing ignores `.git` and returns `hello.md`.
    let entries = list_directory(&dir.0, "")?;
    assert_eq!(entries.len(), 1);
    let first = entries.first().ok_or("expected hello.md entry")?;
    assert_eq!(first.name, "hello.md");
    assert!(!first.is_dir);

    // Path traversal must be rejected with PathTraversal.
    let escape = read_file_view(&dir.0, "../../etc/passwd");
    assert!(matches!(escape, Err(FileApiError::PathTraversal(_))));

    // Reading a valid file returns content and a 64-hex blake3 ETag.
    let view = read_file_view(&dir.0, "hello.md")?;
    assert_eq!(view.content, "# Hello Cockpit\n");
    assert!(!view.is_binary);
    assert_eq!(view.etag.len(), 64);
    Ok(())
}

#[test]
fn tailscale_auth_rejects_unauthorized_user_header() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    let app = AppState::new(
        CockpitState::new(),
        Box::new(MockSessionRuntime::new()),
        AtomicStateStore::new(dir.0.join("state.json")),
        AuthConfig {
            remote_allowed_user: Some("owner@example.com".to_owned()),
            lan_auth: None,
            lan_url: None,
            gateway_mac: None,
        },
    );

    // Matching user allowed.
    let mut ok_headers = HeaderMap::new();
    ok_headers.insert(
        "Tailscale-User-Login",
        HeaderValue::from_static("owner@example.com"),
    );
    assert!(check_tailscale_auth(&ok_headers, &app).is_ok());

    // Missing Tailscale header must fail closed with 403 when auth is configured.
    let empty_headers = HeaderMap::new();
    let missing_err = check_tailscale_auth(&empty_headers, &app)
        .err()
        .ok_or("expected 403 when Tailscale-User-Login header is missing")?;
    assert_eq!(missing_err.status, StatusCode::FORBIDDEN);

    // Cross-origin requests (CSWSH / CSRF) must be rejected with 403.
    let mut evil_headers = HeaderMap::new();
    evil_headers.insert("Host", HeaderValue::from_static("127.0.0.1:7000"));
    evil_headers.insert("Origin", HeaderValue::from_static("https://evil.example"));
    let origin_err = check_same_origin(&evil_headers)
        .err()
        .ok_or("expected 403 for cross-origin request")?;
    assert_eq!(origin_err.status, StatusCode::FORBIDDEN);

    let mut same_headers = HeaderMap::new();
    same_headers.insert("Host", HeaderValue::from_static("127.0.0.1:7000"));
    same_headers.insert("Origin", HeaderValue::from_static("http://127.0.0.1:7000"));
    assert!(check_same_origin(&same_headers).is_ok());

    // Different Tailscale user rejected with 403.
    let mut bad_headers = HeaderMap::new();
    bad_headers.insert(
        "Tailscale-User-Login",
        HeaderValue::from_static("intruder@example.com"),
    );
    let err = check_tailscale_auth(&bad_headers, &app)
        .err()
        .ok_or("expected 403 for unauthorized tailscale user")?;
    assert_eq!(err.status, StatusCode::FORBIDDEN);
    Ok(())
}

#[test]
fn file_and_folder_crud_enforces_workspace_containment() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;

    // Path traversal & root-deletion must be rejected.
    assert!(matches!(
        create_directory(&dir.0, "../escape"),
        Err(FileApiError::PathTraversal(_))
    ));
    assert!(matches!(
        create_file(&dir.0, "../escape.txt", "nope"),
        Err(FileApiError::PathTraversal(_))
    ));
    assert!(matches!(
        delete_path(&dir.0, ""),
        Err(FileApiError::InvalidPath(_))
    ));

    // Create directory & file inside it.
    let created_dir = create_directory(&dir.0, "docs")?;
    assert!(created_dir.is_dir);
    assert_eq!(created_dir.path, "docs");
    assert!(matches!(
        create_directory(&dir.0, "docs"),
        Err(FileApiError::AlreadyExists(_))
    ));

    let created_file = create_file(&dir.0, "docs/plan.md", "# Plan\n")?;
    assert_eq!(created_file.path, "docs/plan.md");
    assert_eq!(created_file.content, "# Plan\n");
    assert!(matches!(
        create_file(&dir.0, "docs/plan.md", "dup"),
        Err(FileApiError::AlreadyExists(_))
    ));

    // Rename file, then rename folder.
    let renamed_file = rename_path(&dir.0, "docs/plan.md", "docs/roadmap.md")?;
    assert_eq!(renamed_file.path, "docs/roadmap.md");
    assert!(!renamed_file.is_dir);

    let renamed_dir = rename_path(&dir.0, "docs", "specs")?;
    assert_eq!(renamed_dir.path, "specs");
    assert!(renamed_dir.is_dir);

    let view = read_file_view(&dir.0, "specs/roadmap.md")?;
    assert_eq!(view.content, "# Plan\n");

    // Delete file, then delete folder.
    delete_path(&dir.0, "specs/roadmap.md")?;
    assert!(matches!(
        read_file_view(&dir.0, "specs/roadmap.md"),
        Err(FileApiError::NotFound(_))
    ));
    delete_path(&dir.0, "specs")?;
    assert!(list_directory(&dir.0, "")?.is_empty());

    Ok(())
}

#[test]
fn multi_root_workspace_lists_reads_creates_renames_and_blocks_root_delete(
) -> Result<(), Box<dyn std::error::Error>> {
    let base = TempDir::new()?;
    let root_a = base.0.join("alpha");
    let root_b = base.0.join("beta");
    fs::create_dir_all(&root_a)?;
    fs::create_dir_all(&root_b)?;
    fs::write(root_a.join("a.txt"), b"from-alpha")?;
    fs::write(root_b.join("b.txt"), b"from-beta")?;

    let roots = vec![root_a, root_b];
    let top = list_directory_multi(&roots, "")?;
    assert_eq!(top.len(), 2);
    assert_eq!(top.first().map(|e| e.path.as_str()), Some("alpha"));
    assert_eq!(top.get(1).map(|e| e.path.as_str()), Some("beta"));

    // Read inside each root
    assert_eq!(
        read_file_view_multi(&roots, "alpha/a.txt")?.content,
        "from-alpha"
    );
    assert_eq!(
        read_file_view_multi(&roots, "beta/b.txt")?.content,
        "from-beta"
    );

    // Create dir & file inside beta, rename across roots, and reject deleting a root slug
    create_directory_multi(&roots, "beta/sub")?;
    let created = create_file_multi(&roots, "beta/sub/c.txt", "hello")?;
    assert_eq!(created.path, "beta/sub/c.txt");
    let moved = rename_path_multi(&roots, "beta/sub/c.txt", "alpha/moved.txt")?;
    assert_eq!(moved.path, "alpha/moved.txt");
    assert_eq!(
        read_file_view_multi(&roots, "alpha/moved.txt")?.content,
        "hello"
    );
    assert!(matches!(
        delete_path_multi(&roots, "alpha"),
        Err(FileApiError::InvalidPath(_))
    ));
    // CRITICAL regression: cross-root rename of "alpha/." must NOT move the workspace root directory.
    assert!(matches!(
        rename_path_multi(&roots, "alpha/.", "beta/stolen"),
        Err(FileApiError::InvalidPath(_))
    ));
    delete_path_multi(&roots, "alpha/moved.txt")?;

    // Slug collision regression: ["app", "app", "app-2"] must yield 3 distinct slugs.
    let slug_base = TempDir::new()?;
    let s1 = slug_base.0.join("d1").join("app");
    let s2 = slug_base.0.join("d2").join("app");
    let s3 = slug_base.0.join("d3").join("app-2");
    fs::create_dir_all(&s1)?;
    fs::create_dir_all(&s2)?;
    fs::create_dir_all(&s3)?;
    let slug_entries = list_directory_multi(&[s1, s2, s3], "")?;
    let slugs: Vec<&str> = slug_entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(slugs, vec!["app", "app-2", "app-2-2"]);

    Ok(())
}

#[cfg(unix)]
#[test]
fn symlink_deletion_unlinks_only_and_atomic_write_preserves_permissions(
) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let dir = TempDir::new()?;
    let target_dir = dir.0.join("important");
    fs::create_dir_all(&target_dir)?;
    fs::write(target_dir.join("keep.txt"), b"precious")?;

    // Deleting a symlink to a directory must unlink the symlink, NOT delete `important/`.
    symlink(&target_dir, dir.0.join("link_to_important"))?;
    delete_path(&dir.0, "link_to_important")?;
    assert!(target_dir.join("keep.txt").is_file());
    assert!(fs::symlink_metadata(dir.0.join("link_to_important")).is_err());

    // Dangling symlink must be detected as AlreadyExists on create_file.
    symlink(dir.0.join("missing_target"), dir.0.join("dangling"))?;
    assert!(matches!(
        create_file(&dir.0, "dangling", "overwrite"),
        Err(FileApiError::AlreadyExists(_))
    ));

    // write_file_atomic must preserve executable permissions (0755).
    let script = dir.0.join("run.sh");
    fs::write(&script, b"#!/bin/sh\necho hi\n")?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    let view = read_file_view(&dir.0, "run.sh")?;
    write_file_atomic(&dir.0, "run.sh", &view.etag, "#!/bin/sh\necho updated\n")?;
    let mode = fs::metadata(&script)?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);

    Ok(())
}

#[test]
fn lan_auth_and_gateway_mac_and_tls_generation() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;

    // Pure Linux /proc/net/{route,arp} parser picks lowest-metric route & checks interface + ATF_COM
    let route_sample = "\
Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT
eth0\t00000000\t0201A8C0\t0003\t0\t0\t900\t00000000\t0\t0\t0
wlp2s0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0
";
    let arp_sample = "\
IP address       HW type     Flags       HW address            Mask     Device
192.168.1.2      0x1         0x2         11:22:33:44:55:66     *        eth0
192.168.1.1      0x1         0x0         00:00:00:00:00:00     *        wlp2s0
192.168.1.1      0x1         0x2         aa:bb:cc:dd:ee:01     *        wlp2s0
";
    let mac = parse_default_gateway_mac(route_sample, arp_sample)
        .ok_or("expected gateway MAC to be parsed")?;
    assert_eq!(mac.to_string(), "aa:bb:cc:dd:ee:01");

    // Write-only Argon2id LAN password + signed session cookie
    assert!(load_lan_auth(&dir.0).is_none());
    let creds = save_lan_password(&dir.0, "kitchen-secret-99")?;
    assert!(!creds.password_hash.contains("kitchen-secret-99"));
    assert!(verify_lan_password(
        "kitchen-secret-99",
        &creds.password_hash
    ));
    assert!(!verify_lan_password("wrong-password", &creds.password_hash));
    let loaded = load_lan_auth(&dir.0).ok_or("expected saved lan-auth.json")?;
    assert_eq!(loaded.password_hash, creds.password_hash);
    assert!(save_lan_password(&dir.0, "short").is_err());

    let signed = sign_lan_session_cookie(&creds.session_secret, 2_000_000_000);
    assert!(verify_lan_session_cookie(
        &creds.session_secret,
        &signed,
        1_900_000_000
    ));
    assert!(!verify_lan_session_cookie(
        &creds.session_secret,
        &signed,
        2_000_000_001
    ));
    assert!(!verify_lan_session_cookie(
        &creds.session_secret,
        "kitchen-secret-99",
        1_900_000_000
    ));

    // Local-CA / self-signed TLS acceptor builds cleanly for private LAN IP
    let _acceptor = ensure_lan_tls_acceptor(
        &dir.0.join("tls"),
        std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 42)),
        "kitchen-host",
    )?;

    // Independent LAN & VPN auth checks on the same AppState
    let app = AppState::new(
        CockpitState::new(),
        Box::new(MockSessionRuntime::new()),
        AtomicStateStore::new(dir.0.join("state.json")),
        AuthConfig {
            remote_allowed_user: Some("owner@example.com".to_owned()),
            lan_auth: Some(creds),
            lan_url: Some("https://192.168.1.42:7443".to_owned()),
            gateway_mac: Some("aa:bb:cc:dd:ee:01".to_owned()),
        },
    );

    // CRITICAL regression: Host: localhost + spoofed Tailscale-User-Login on HomeLan channel MUST fail 401!
    let mut spoofed_lan = HeaderMap::new();
    spoofed_lan.insert("Host", HeaderValue::from_static("127.0.0.1:7000"));
    spoofed_lan.insert(
        "Tailscale-User-Login",
        HeaderValue::from_static("owner@example.com"),
    );
    let err = check_channel_auth(&spoofed_lan, IngressChannel::HomeLan, &app)
        .err()
        .ok_or("expected 401 for spoofed Host/Tailscale header on HomeLan channel")?;
    assert_eq!(err.status, StatusCode::UNAUTHORIZED);

    // HomeLan channel with valid signed __Host-cockpit_lan cookie -> Ok; raw password as cookie -> 401
    let mut lan_with_cookie = HeaderMap::new();
    lan_with_cookie.insert("Host", HeaderValue::from_static("192.168.1.42:7443"));
    lan_with_cookie.insert(
        "Cookie",
        HeaderValue::from_str(&format!("__Host-cockpit_lan={signed}"))?,
    );
    assert!(check_channel_auth(&lan_with_cookie, IngressChannel::HomeLan, &app).is_ok());

    // RemoteProxy channel with Tailscale-User-Login + Unix-socket Host: localhost + X-Forwarded-Host -> Ok
    let mut vpn_headers = HeaderMap::new();
    vpn_headers.insert("Host", HeaderValue::from_static("localhost"));
    vpn_headers.insert(
        "X-Forwarded-Host",
        HeaderValue::from_static("mybox.tailnet.ts.net"),
    );
    vpn_headers.insert(
        "Origin",
        HeaderValue::from_static("https://mybox.tailnet.ts.net"),
    );
    vpn_headers.insert(
        "Tailscale-User-Login",
        HeaderValue::from_static("owner@example.com"),
    );
    assert!(check_channel_auth(&vpn_headers, IngressChannel::RemoteProxy, &app).is_ok());

    // CRITICAL regression: unstripped Remote-User header MUST NOT bypass Tailscale-User-Login
    let mut remote_user_headers = HeaderMap::new();
    remote_user_headers.insert("Remote-User", HeaderValue::from_static("owner@example.com"));
    let err = check_channel_auth(&remote_user_headers, IngressChannel::RemoteProxy, &app)
        .err()
        .ok_or("expected 403 rejecting Remote-User fallback on RemoteProxy")?;
    assert_eq!(err.status, StatusCode::FORBIDDEN);

    // HIGH regression: DNS rebinding Host on Loopback channel MUST be rejected 403
    let mut rebind_headers = HeaderMap::new();
    rebind_headers.insert(
        "Host",
        HeaderValue::from_static("rebind.attacker.test:7000"),
    );
    rebind_headers.insert(
        "Origin",
        HeaderValue::from_static("http://rebind.attacker.test:7000"),
    );
    let err = check_channel_auth(&rebind_headers, IngressChannel::Loopback, &app)
        .err()
        .ok_or("expected 403 for DNS rebinding Host on Loopback")?;
    assert_eq!(err.status, StatusCode::FORBIDDEN);

    // RemoteProxy channel with wrong user or missing header -> 403 FORBIDDEN
    let mut wrong_user = HeaderMap::new();
    wrong_user.insert(
        "Tailscale-User-Login",
        HeaderValue::from_static("intruder@example.com"),
    );
    let err = check_channel_auth(&wrong_user, IngressChannel::RemoteProxy, &app)
        .err()
        .ok_or("expected 403 for wrong RemoteProxy user")?;
    assert_eq!(err.status, StatusCode::FORBIDDEN);

    let err = check_channel_auth(&HeaderMap::new(), IngressChannel::RemoteProxy, &app)
        .err()
        .ok_or("expected 403 for missing RemoteProxy identity header")?;
    assert_eq!(err.status, StatusCode::FORBIDDEN);

    // RemoteProxy channel MUST fail closed when allowed_tailscale_user is None
    let unconfigured_app = AppState::new(
        CockpitState::new(),
        Box::new(MockSessionRuntime::new()),
        AtomicStateStore::new(dir.0.join("state2.json")),
        AuthConfig::default(),
    );
    let err = check_channel_auth(&vpn_headers, IngressChannel::RemoteProxy, &unconfigured_app)
        .err()
        .ok_or("expected 403 fail-closed when RemoteProxy allowed user is unset")?;
    assert_eq!(err.status, StatusCode::FORBIDDEN);

    // Local host browser on Loopback stays open even when RemoteProxy user is configured
    assert!(check_channel_auth(&HeaderMap::new(), IngressChannel::Loopback, &app).is_ok());

    Ok(())
}

#[test]
fn plugin_discovery_and_status_file_sanitization_work() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;

    // Unit metadata parsing inside [Unit] section only
    let unit_text = "\
[Unit]
Description=Expose Cockpit over a private Tailscale tailnet
X-Cockpit-Label=Tailscale VPN
X-Cockpit-Slot=ingress

[Service]
X-Cockpit-Label=IgnoredOutsideUnit
ExecStart=/bin/true
";
    let parsed = parse_unit_metadata(PluginId::new("tailscale")?, unit_text);
    assert_eq!(parsed.label, "Tailscale VPN");
    assert_eq!(parsed.slot, PluginSlot::Ingress);
    assert_eq!(
        parsed.description.as_deref(),
        Some("Expose Cockpit over a private Tailscale tailnet")
    );

    let tool_unit = "[Unit]\nX-Cockpit-Slot=tool\n";
    let parsed_tool = parse_unit_metadata(PluginId::new("metrics")?, tool_unit);
    assert_eq!(parsed_tool.label, "Metrics");
    assert_eq!(parsed_tool.slot, PluginSlot::Tool);
    assert_eq!(parsed_tool.description, None);

    // Discovery ignores non-matching filenames and invalid plugin IDs, sorts by ID
    fs::write(
        dir.0.join("cockpit-plugin-zeta.service"),
        "[Unit]\nDescription=Z\n",
    )?;
    fs::write(dir.0.join("cockpit-plugin-alpha.service"), unit_text)?;
    fs::write(dir.0.join("cockpit-plugin-BAD.service"), "[Unit]\n")?;
    fs::write(dir.0.join("cockpit-plugin-a@b.service"), "[Unit]\n")?;
    fs::write(dir.0.join("other.service"), "[Unit]\n")?;
    let discovered = discover_plugins_in_dir(&dir.0);
    let ids: Vec<&str> = discovered.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, vec!["alpha", "zeta"]);

    // Status file reading: valid JSON, XSS URL stripped, >4KiB rejected, invalid JSON rejected
    let ok_status = dir.0.join("ok.json");
    fs::write(
        &ok_status,
        r#"{"state":"needs_action","summary":"Sign in","url":"javascript:alert(1)","url_label":"Login"}"#,
    )?;
    let parsed_status = read_status_file(&ok_status).ok_or("expected valid status file")?;
    assert_eq!(parsed_status.state, PluginState::NeedsAction);
    assert_eq!(parsed_status.summary.as_deref(), Some("Sign in"));
    assert_eq!(parsed_status.url, None);
    assert_eq!(parsed_status.url_label.as_deref(), Some("Login"));

    let valid_url_status = dir.0.join("https.json");
    fs::write(
        &valid_url_status,
        r#"{"state":"active","summary":"Online","url":"https://box.ts.net"}"#,
    )?;
    let parsed_https = read_status_file(&valid_url_status).ok_or("expected https status")?;
    assert_eq!(parsed_https.url.as_deref(), Some("https://box.ts.net"));

    let big_status = dir.0.join("big.json");
    fs::write(&big_status, "x".repeat(5000))?;
    assert!(read_status_file(&big_status).is_none());

    let bad_json = dir.0.join("bad.json");
    fs::write(&bad_json, "{not-json")?;
    assert!(read_status_file(&bad_json).is_none());
    assert!(read_status_file(&dir.0.join("missing.json")).is_none());

    // Zero-restart persisted remote.json (0600) save/load/clear + validation
    let cfg_dir = dir.0.join("cockpit-cfg");
    assert_eq!(load_remote_allowed_user_from_dir(&cfg_dir), None);
    assert!(save_remote_allowed_user_to_dir(&cfg_dir, Some("bad user")).is_err());
    assert!(save_remote_allowed_user_to_dir(&cfg_dir, Some(&"a".repeat(255))).is_err());

    let saved = save_remote_allowed_user_to_dir(&cfg_dir, Some("  owner@example.com  "))?;
    assert_eq!(saved.as_deref(), Some("owner@example.com"));
    assert_eq!(
        load_remote_allowed_user_from_dir(&cfg_dir).as_deref(),
        Some("owner@example.com")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(cfg_dir.join("remote.json"))?
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(save_remote_allowed_user_to_dir(&cfg_dir, None)?, None);
    assert_eq!(load_remote_allowed_user_from_dir(&cfg_dir), None);

    Ok(())
}

#[test]
fn nested_git_repos_and_gitignore_dimming_work() -> Result<(), Box<dyn std::error::Error>> {
    use std::process::Command;

    // 1. Pure parser unit checks (porcelain v2 + check-ignore)
    let raw_status = b"# branch.oid abcdef\x00# branch.head main\x00# branch.ab +3 -1\x001 .M N... 100644 100644 100644 0 0 a.rs\x002 R. N... 100644 100644 100644 0 0 R100 new.rs\x00old.rs\x00";
    let parsed = cockpitd::git::parse_status_v2_z(raw_status);
    assert_eq!(parsed.branch.as_deref(), Some("main"));
    assert_eq!(parsed.ahead, 3);
    assert!(parsed.dirty);

    let detached = cockpitd::git::parse_status_v2_z(b"# branch.head (detached)\0");
    assert_eq!(detached.branch.as_deref(), Some("detached"));
    assert!(!detached.dirty);

    let ignored_set = cockpitd::git::parse_check_ignore_z(b"notes.log\0sub/build\0");
    assert!(ignored_set.contains("notes.log"));
    assert!(ignored_set.contains("sub/build"));

    // 2. Real workspace with outer git repo + .gitignore + nested dedicated git repo
    let dir = TempDir::new()?;
    let outer = dir.0.join("second-brain");
    let nested = outer.join("repos/cockpit-sub");
    fs::create_dir_all(&nested)?;

    let run_git =
        |cwd: &std::path::Path, args: &[&str]| -> Result<(), Box<dyn std::error::Error>> {
            let status = Command::new("git")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .status()?;
            assert!(status.success(), "git {args:?} failed in {}", cwd.display());
            Ok(())
        };

    run_git(&outer, &["init", "-b", "main"])?;
    fs::write(outer.join(".gitignore"), "*.log\nrepos/\n")?;
    fs::write(outer.join("tracked.md"), "# Tracked\n")?;
    fs::write(outer.join("ignored.log"), "secret\n")?;

    run_git(&nested, &["init", "-b", "feat-git"])?;
    fs::write(nested.join("lib.rs"), "pub fn ok() {}\n")?;

    // Outer root listing: tracked.md is not ignored, ignored.log IS ignored, repos is ignored
    let root_entries = list_directory(&outer, "")?;
    let tracked_entry = root_entries
        .iter()
        .find(|e| e.name == "tracked.md")
        .ok_or("missing tracked.md")?;
    assert!(!tracked_entry.is_git_ignored);
    assert!(!tracked_entry.is_git_repo);

    let ignored_entry = root_entries
        .iter()
        .find(|e| e.name == "ignored.log")
        .ok_or("missing ignored.log")?;
    assert!(ignored_entry.is_git_ignored);

    // Nested repo folder inside `repos/` is detected as a dedicated git repo (NOT dimmed as ignored!)
    let repos_entries = list_directory(&outer, "repos")?;
    let nested_entry = repos_entries
        .iter()
        .find(|e| e.name == "cockpit-sub")
        .ok_or("missing cockpit-sub")?;
    assert!(nested_entry.is_git_repo);
    assert!(!nested_entry.is_git_ignored);
    assert_eq!(nested_entry.git_branch.as_deref(), Some("feat-git"));
    assert!(nested_entry.git_dirty);

    // Multi-root listing also detects dedicated git repo roots
    let multi = list_directory_multi(&[outer.clone(), nested.clone()], "")?;
    let multi_nested = multi
        .iter()
        .find(|e| e.name == "cockpit-sub")
        .ok_or("missing multi-root cockpit-sub")?;
    assert!(multi_nested.is_git_repo);
    assert_eq!(multi_nested.git_branch.as_deref(), Some("feat-git"));

    // Security regression: symlinked external repo & escaping `.git` gitdir pointer MUST NOT be inspected
    let outside = dir.0.join("outside-secret-repo");
    fs::create_dir_all(&outside)?;
    run_git(&outside, &["init", "-b", "secret-branch"])?;

    let escaped_gitdir = outer.join("fake-worktree");
    fs::create_dir_all(&escaped_gitdir)?;
    fs::write(
        escaped_gitdir.join(".git"),
        format!("gitdir: {}\n", outside.join(".git").display()),
    )?;
    let canonical_outer = fs::canonicalize(&outer)?;
    assert!(!cockpitd::git::has_contained_git_marker(
        &escaped_gitdir,
        &canonical_outer
    ));

    #[cfg(unix)]
    {
        let sym_repo = outer.join("symlinked-outside");
        std::os::unix::fs::symlink(&outside, &sym_repo)?;
        assert!(!cockpitd::git::has_contained_git_marker(
            &sym_repo,
            &canonical_outer
        ));
    }

    // Deadlock regression: >2,200 ignored filenames (~75+ KiB stdout) MUST NOT deadlock Unix pipes
    let many_names: Vec<String> = (0..2200)
        .map(|i| format!("very_long_ignored_artifact_file_number_{i:05}.log"))
        .collect();
    let ignored_many = cockpitd::git::batch_check_ignored(&outer, &outer, &many_names);
    assert_eq!(ignored_many.len(), 2200);

    Ok(())
}
