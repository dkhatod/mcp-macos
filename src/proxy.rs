//! Stdio ↔ daemon-socket byte proxy for `mcp-macos --daemon`.
//!
//! The terminal-side process must hold **no** TCC grants, so it does no
//! AppleScript and loads no policy: it opens `<state_dir>/mcp-macos.sock`,
//! then copies bytes in both directions until the session ends. Framing
//! (ndjson JSON-RPC) is untouched on purpose — whatever the MCP client sends
//! arrives byte-identical at the daemon and vice versa.
//!
//! Failure modes are never silent:
//! - no socket / nobody listening → one actionable sentence naming the
//!   install script and the `launchctl bootstrap` command, exit non-zero;
//! - the daemon goes away mid-session → the proxy returns an error instead of
//!   hanging on an open stdin.

use std::io;
use std::path::Path;

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;

/// One actionable sentence for "the daemon is not there", naming both the
/// install script and the `launchctl bootstrap` command.
pub fn not_running_message(socket: &Path) -> String {
    format!(
        "mcp-macos: no daemon is listening on {} — install and start it with \
         packaging/install-daemon.sh (or: launchctl bootstrap gui/$UID \
         ~/Library/LaunchAgents/com.dkat.mcp-macosd.plist), then retry",
        socket.display()
    )
}

/// One actionable sentence for "the daemon connection broke", reusing the
/// install/bootstrap guidance.
pub fn connection_lost_message(socket: &Path, err: &io::Error) -> String {
    format!(
        "mcp-macos: the daemon connection on {} failed ({err}) — check \
         `launchctl print gui/$UID/com.dkat.mcp-macosd` and restart it with \
         packaging/install-daemon.sh (or: launchctl kickstart -k \
         gui/$UID/com.dkat.mcp-macosd)",
        socket.display()
    )
}

/// Connects to the daemon socket. Fails fast with the OS error
/// (`NotFound` / `ConnectionRefused`) when no daemon is running.
pub async fn connect(socket: &Path) -> io::Result<UnixStream> {
    UnixStream::connect(socket).await
}

/// Outcome of a finished stdio ↔ socket session.
#[derive(Debug, PartialEq, Eq)]
pub enum ProxyEnd {
    /// The MCP client closed its stdin and every in-flight response was
    /// forwarded back. A normal shutdown.
    ClientClosed,
    /// The daemon closed the socket while the client still had stdin open
    /// (daemon killed or restarted). An error: the client would otherwise
    /// hang forever waiting for a response.
    DaemonClosed,
}

/// Copies bytes both ways between a client stream pair (`client_in` is the
/// MCP client's stdin as read by us; `client_out` is our stdout as the
/// client reads it) and `stream` (the daemon socket).
///
/// Returns [`ProxyEnd::ClientClosed`] after an orderly client EOF (the socket
/// write half is shut down so the daemon ends its session and finishes any
/// in-flight responses), or [`ProxyEnd::DaemonClosed`] when the daemon drops
/// the connection first.
pub async fn pipe<R, W>(client_in: R, client_out: W, stream: UnixStream) -> io::Result<ProxyEnd>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let (mut sock_r, mut sock_w) = stream.into_split();
    let client_closed = Arc::new(AtomicBool::new(false));
    let flag = client_closed.clone();
    let upstream = tokio::spawn(async move {
        let mut client_in = client_in;
        let result = tokio::io::copy(&mut client_in, &mut sock_w).await;
        // Set the flag BEFORE shutdown so the daemon cannot observe EOF and
        // close the socket while we still believe the client is connected.
        flag.store(true, Ordering::SeqCst);
        let _ = sock_w.shutdown().await;
        result
    });

    let mut client_out = client_out;
    let downstream = tokio::io::copy(&mut sock_r, &mut client_out).await;
    let _ = client_out.flush().await;
    let client_finished = client_closed.load(Ordering::SeqCst);
    upstream.abort();
    downstream?;
    if client_finished {
        Ok(ProxyEnd::ClientClosed)
    } else {
        Ok(ProxyEnd::DaemonClosed)
    }
}

/// Runs the production proxy: `tokio` stdin/stdout ↔ `socket`.
pub async fn run_stdio(socket: &Path) -> io::Result<ProxyEnd> {
    let stream = connect(socket).await?;
    pipe(tokio::io::stdin(), tokio::io::stdout(), stream).await
}
