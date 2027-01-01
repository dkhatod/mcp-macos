//! Daemon transport tests (Linux-safe, no real apps): the unix-socket
//! framing round trip through the daemon and the stdio proxy, the peer-uid
//! access check, socket permissions, and the "no daemon" guidance.

use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2026-07-28","capabilities":{},"clientInfo":{"name":"daemon-test","version":"0"}}}"#;
const INITIALIZED: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
const LIST_TOOLS: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#;

async fn read_line<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> serde_json::Value {
    let mut line = String::new();
    let n = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
        .await
        .expect("timed out waiting for a daemon response")
        .expect("read failed");
    assert!(n > 0, "daemon closed before a response arrived");
    serde_json::from_str(line.trim()).expect("response was not valid JSON")
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// Framing/transport proof: a JSON-RPC initialize + tools/list round trip
/// through the real unix socket, with the stdio proxy in the middle, served
/// by the mock/in-process MacosServer (no Apple apps involved).
#[tokio::test]
async fn daemon_socket_roundtrips_initialize_and_tools_list_via_proxy() {
    let dir = tempfile::tempdir().unwrap();
    let sock = mcp_macos::daemon::socket_path(dir.path());
    let listener = mcp_macos::daemon::bind_socket(&sock).expect("bind daemon socket");
    let uid = mcp_macos::daemon::current_uid();
    let server = mcp_macos::MacosServer::new(dir.path().to_path_buf());
    let daemon = tokio::spawn(mcp_macos::daemon::serve_listener(
        listener,
        server,
        uid,
        mcp_macos::daemon::peer_uid,
    ));

    // Stand-ins for the MCP client's pipes: it writes into client_in_w and
    // reads from client_out_r; the proxy gets the opposite ends.
    let (mut client_in_w, proxy_in) = tokio::io::duplex(64 * 1024);
    let (proxy_out, client_out_r) = tokio::io::duplex(64 * 1024);
    let stream = UnixStream::connect(&sock).await.expect("connect to daemon");
    let proxy_task = tokio::spawn(mcp_macos::proxy::pipe(proxy_in, proxy_out, stream));
    let mut reader = BufReader::new(client_out_r);

    // initialize
    client_in_w
        .write_all(format!("{INITIALIZE}\n").as_bytes())
        .await
        .unwrap();
    client_in_w.flush().await.unwrap();
    let init = read_line(&mut reader).await;
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["protocolVersion"], "2026-07-28");
    assert!(init["result"]["serverInfo"]["name"].is_string());

    // notifications/initialized + tools/list
    client_in_w
        .write_all(format!("{INITIALIZED}\n{LIST_TOOLS}\n").as_bytes())
        .await
        .unwrap();
    client_in_w.flush().await.unwrap();
    let listed = read_line(&mut reader).await;
    assert_eq!(listed["id"], 2);
    let tools = listed["result"]["tools"]
        .as_array()
        .expect("tools/list must return a tools array");
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"permissions_check"), "{names:?}");
    assert!(names.contains(&"mail_search"), "{names:?}");
    assert!(names.contains(&"messages_read"), "{names:?}");

    // Client closes stdin: the proxy shuts the socket write half, the daemon
    // session ends, and the proxy finishes cleanly (no hang).
    drop(client_in_w);
    let end = tokio::time::timeout(Duration::from_secs(5), proxy_task)
        .await
        .expect("proxy hung after client EOF")
        .expect("proxy task panicked")
        .expect("proxy returned an error on orderly close");
    assert_eq!(end, mcp_macos::proxy::ProxyEnd::ClientClosed);

    daemon.abort();
}

/// Access check: a peer whose reported uid differs from the daemon's is
/// dropped before any MCP traffic, while the same listener keeps serving an
/// allowed peer afterwards. The credential lookup is a test double (the test
/// cannot change uids on Linux); production passes `daemon::peer_uid`.
#[tokio::test]
async fn daemon_refuses_a_peer_with_a_foreign_uid_then_serves_an_allowed_one() {
    let dir = tempfile::tempdir().unwrap();
    let sock = mcp_macos::daemon::socket_path(dir.path());
    let listener = mcp_macos::daemon::bind_socket(&sock).expect("bind daemon socket");
    let uid = mcp_macos::daemon::current_uid();
    let server = mcp_macos::MacosServer::new(dir.path().to_path_buf());

    // First accepted connection reports a foreign uid; the second reports
    // the daemon's own uid.
    let seen = Arc::new(AtomicUsize::new(0));
    let peer_uid_of = {
        let seen = seen.clone();
        move |_s: &UnixStream| {
            let n = seen.fetch_add(1, Ordering::SeqCst);
            Ok(if n == 0 { uid + 1 } else { uid })
        }
    };
    let daemon = tokio::spawn(mcp_macos::daemon::serve_listener(
        listener,
        server,
        uid,
        peer_uid_of,
    ));

    // Peer 1 (foreign uid): sends initialize, must receive nothing at all.
    let (mut r, mut w) = UnixStream::connect(&sock)
        .await
        .expect("connect (refused peer)")
        .into_split();
    let _ = w.write_all(format!("{INITIALIZE}\n").as_bytes()).await;
    let _ = w.flush().await;
    drop(w);
    let mut buf = Vec::new();
    match tokio::time::timeout(Duration::from_secs(2), r.read_to_end(&mut buf)).await {
        Ok(Ok(_)) => {}
        // Dropping a socket with unread data may reset the connection; both
        // outcomes prove the peer was refused without being served.
        Ok(Err(e)) if e.kind() == ErrorKind::ConnectionReset => {}
        other => panic!("unexpected outcome for refused peer: {other:?}"),
    }
    assert!(
        buf.is_empty(),
        "refused peer must not receive MCP data, got: {:?}",
        String::from_utf8_lossy(&buf)
    );

    // Peer 2 (same uid): the same listener still serves it normally.
    let stream = UnixStream::connect(&sock)
        .await
        .expect("connect (allowed peer)");
    let (r2, mut w2) = stream.into_split();
    w2.write_all(format!("{INITIALIZE}\n").as_bytes())
        .await
        .unwrap();
    w2.flush().await.unwrap();
    let mut reader = BufReader::new(r2);
    let init = read_line(&mut reader).await;
    assert_eq!(init["id"], 1);
    assert!(init["result"]["serverInfo"]["name"].is_string());
    drop(w2);

    daemon.abort();
}

/// Socket discipline: the socket is 0600 inside a directory tightened to
/// 0700, and a regular file at the socket path is never deleted.
#[tokio::test]
async fn socket_is_0600_in_a_0700_state_dir() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();

    let sock = mcp_macos::daemon::socket_path(&state);
    let listener = mcp_macos::daemon::bind_socket(&sock).expect("bind");
    assert_eq!(mode(&sock), 0o600, "socket mode");
    assert_eq!(mode(&state), 0o700, "state dir mode");
    drop(listener);

    // Re-binding over a stale socket succeeds.
    let sock2 = dir.path().join("fresh").join("mcp-macos.sock");
    let _l = mcp_macos::daemon::bind_socket(&sock2).expect("bind fresh");
    let _l2 = mcp_macos::daemon::bind_socket(&sock2).expect("rebind over stale socket");

    // A non-socket file at the path is refused, not deleted.
    let plain = dir.path().join("plain").join("mcp-macos.sock");
    std::fs::create_dir_all(plain.parent().unwrap()).unwrap();
    std::fs::write(&plain, b"keep me").unwrap();
    let err = mcp_macos::daemon::bind_socket(&plain).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&plain).unwrap(), b"keep me");
}

/// No daemon: connecting fails fast and the guidance is one actionable
/// sentence naming the install script and the launchctl bootstrap command.
#[tokio::test]
async fn missing_daemon_fails_fast_with_actionable_guidance() {
    let dir = tempfile::tempdir().unwrap();
    let sock = mcp_macos::daemon::socket_path(dir.path());
    let err = mcp_macos::proxy::connect(&sock)
        .await
        .expect_err("connect must fail when no daemon is listening");
    assert!(
        matches!(
            err.kind(),
            ErrorKind::NotFound | ErrorKind::ConnectionRefused
        ),
        "unexpected error kind: {err:?}"
    );

    let msg = mcp_macos::proxy::not_running_message(&sock);
    assert!(msg.contains("install-daemon.sh"), "{msg}");
    assert!(msg.contains("launchctl bootstrap"), "{msg}");
    assert!(msg.contains(&sock.display().to_string()), "{msg}");

    let lost = mcp_macos::proxy::connection_lost_message(&sock, &err);
    assert!(lost.contains("launchctl"), "{lost}");
}

/// Daemon dies mid-session: the proxy reports it instead of hanging on an
/// open stdin.
#[tokio::test]
async fn proxy_reports_daemon_close_instead_of_hanging() {
    let dir = tempfile::tempdir().unwrap();
    let sock = mcp_macos::daemon::socket_path(dir.path());
    let listener = mcp_macos::daemon::bind_socket(&sock).expect("bind");

    // Accept the connection, then drop it immediately (daemon "crash").
    let acceptor = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        drop(stream);
    });

    let stream = UnixStream::connect(&sock).await.unwrap();
    // The client never closes its stdin during the test.
    let (_client_in_w, proxy_in) = tokio::io::duplex(1024);
    let (proxy_out, _client_out_r) = tokio::io::duplex(1024);
    let end = tokio::time::timeout(
        Duration::from_secs(5),
        mcp_macos::proxy::pipe(proxy_in, proxy_out, stream),
    )
    .await
    .expect("proxy hung after daemon closed")
    .expect("pipe should surface the closed socket as an outcome");
    assert_eq!(end, mcp_macos::proxy::ProxyEnd::DaemonClosed);

    acceptor.await.unwrap();
}

/// Transport selection: the default stays stdio; only `--daemon` or
/// `MCP_MACOS_TRANSPORT=socket` opts in, and unknown values warn + stay
/// on stdio.
#[test]
fn transport_selection_defaults_to_stdio() {
    let d = mcp_macos::daemon::wants_socket;
    assert_eq!(d(false, None), (false, None));
    assert_eq!(d(false, Some("stdio")), (false, None));
    assert_eq!(d(false, Some("socket")), (true, None));
    assert_eq!(d(false, Some("daemon")), (true, None));
    assert_eq!(d(true, Some("stdio")), (true, None));
    let (on, warn) = d(false, Some("http"));
    assert!(!on);
    assert!(warn.unwrap().contains("MCP_MACOS_TRANSPORT"));
}

/// Peer check as a pure predicate (the wired path is exercised above).
#[test]
fn peer_allowed_only_matches_the_same_uid() {
    assert!(mcp_macos::daemon::peer_allowed(501, 501));
    assert!(!mcp_macos::daemon::peer_allowed(0, 501));
    assert!(!mcp_macos::daemon::peer_allowed(502, 501));
}
