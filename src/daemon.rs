//! Grant-scoped daemon transport: a per-user unix-domain socket.
//!
//! Today's default is stdio: the MCP client spawns `mcp-macos` as a child of
//! its terminal, so every TCC grant the server uses (Automation to Mail /
//! Calendar / Messages, historically Full Disk Access) attaches to the
//! *terminal* and is inherited by every shell command and every other CLI
//! agent. macOS gives a distinct privacy identity only to a program started
//! by launchd or Launch Services.
//!
//! `mcp-macosd` is that long-running process: a LaunchAgent whose
//! `ProgramArguments` point into a signed `.app` bundle. It serves the same
//! [`crate::MacosServer`] over a unix socket at `<state_dir>/mcp-macos.sock`;
//! the terminal-side `mcp-macos --daemon` process only proxies bytes between
//! its own stdio and that socket and therefore holds no grants at all.
//!
//! Socket discipline:
//! - parent directory `<state_dir>` is `0700`, socket is `0600`;
//! - every accepted peer's effective uid must equal the daemon's own
//!   (`SO_PEERCRED` on Linux, `LOCAL_PEERCRED` on macOS, both through
//!   [`tokio::net::UnixStream::peer_cred`]); anyone else is dropped before a
//!   single byte of MCP traffic is read or written.
//!
//! When launchd starts the job with a `Sockets` dictionary, the listener
//! arrives through `launch_activate_socket("Listener", …)` (the fd is not 0)
//! rather than from a fresh `bind`; otherwise the daemon binds the path
//! itself, which is what tests and manual runs use.

use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};

use tokio::net::{UnixListener, UnixStream};

/// File name of the daemon socket inside the state directory.
pub const SOCKET_FILE: &str = "mcp-macos.sock";
/// Name of the `Sockets` entry in the LaunchAgent plist.
pub const LAUNCHD_SOCKET_NAME: &str = "Listener";
/// Environment alternative to `--daemon`: `socket` | `stdio`.
pub const ENV_TRANSPORT: &str = "MCP_MACOS_TRANSPORT";

/// `<state_dir>/mcp-macos.sock`.
pub fn socket_path(state_dir: &Path) -> PathBuf {
    state_dir.join(SOCKET_FILE)
}

/// Default state directory: `~/.personai/state` (or a relative fallback when
/// `HOME` is unset).
pub fn default_state_dir() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join(".personai").join("state"),
        None => PathBuf::from(".personai/state"),
    }
}

/// Effective uid of this process (`geteuid(2)`).
pub fn current_uid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: geteuid(2) has no preconditions and cannot fail.
    unsafe { geteuid() }
}

/// Effective uid of the process that connected on `stream`.
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    Ok(stream.peer_cred()?.uid())
}

/// The access check: a peer may talk to the daemon only when it runs as the
/// same effective user. Anyone else is refused before any MCP traffic.
pub fn peer_allowed(peer: u32, expected: u32) -> bool {
    peer == expected
}

/// Decides whether the stdio CLI should connect to the daemon socket:
/// `--daemon` wins; otherwise `MCP_MACOS_TRANSPORT` (`socket` or `stdio`).
/// Unknown env values return a warning and keep today's stdio behaviour.
pub fn wants_socket(flag: bool, env_value: Option<&str>) -> (bool, Option<String>) {
    if flag {
        return (true, None);
    }
    match env_value.map(str::trim) {
        None => (false, None),
        Some(v) if v.is_empty() || v.eq_ignore_ascii_case("stdio") => (false, None),
        Some(v) if v.eq_ignore_ascii_case("socket") || v.eq_ignore_ascii_case("daemon") => {
            (true, None)
        }
        Some(other) => (
            false,
            Some(format!(
                "config: unknown {ENV_TRANSPORT}='{other}' (expected 'socket' or 'stdio'); using stdio"
            )),
        ),
    }
}

/// Binds the daemon socket for direct (non-launchd) use: tightens the parent
/// directory to `0700`, removes a stale socket, binds, and chmods the socket
/// to `0600`. Refuses to delete a non-socket file sitting at `path`.
pub fn bind_socket(path: &Path) -> io::Result<UnixListener> {
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} exists and is not a socket", path.display()),
                ));
            }
            std::fs::remove_file(path)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// The listener launchd created from the plist's `Sockets` dictionary
/// (`launch_activate_socket(3)`), if this process was started by launchd
/// with one. `Ok(None)` when there is no such socket (manual runs, tests).
#[cfg(target_os = "macos")]
pub fn activated_socket(name: &str) -> io::Result<Option<UnixListener>> {
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::os::fd::FromRawFd;

    unsafe extern "C" {
        fn launch_activate_socket(
            name: *const c_char,
            fds: *mut *mut c_int,
            cnt: *mut usize,
        ) -> c_int;
        fn free(ptr: *mut c_void);
        fn close(fd: c_int) -> c_int;
    }

    let cname = CString::new(name)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "socket name contains NUL"))?;
    let mut fds: *mut c_int = std::ptr::null_mut();
    let mut cnt: usize = 0;
    // SAFETY: launch_activate_socket writes a malloc'd array of fds and its
    // count; the array is freed below and only fds[0] is taken.
    let rc = unsafe { launch_activate_socket(cname.as_ptr(), &mut fds, &mut cnt) };
    if rc != 0 || fds.is_null() || cnt == 0 {
        if !fds.is_null() {
            // SAFETY: malloc'd by launch_activate_socket, not freed yet.
            unsafe { free(fds.cast::<c_void>()) };
        }
        return Ok(None);
    }
    // SAFETY: cnt >= 1 and fds points at cnt descriptors.
    let raw = unsafe { *fds };
    for i in 1..cnt {
        // SAFETY: in-bounds; extra listeners are not ours to keep.
        let extra = unsafe { *fds.add(i) };
        if extra >= 0 {
            // SAFETY: an owned open descriptor from launchd.
            unsafe {
                close(extra);
            }
        }
    }
    // SAFETY: array allocated by launch_activate_socket.
    unsafe { free(fds.cast::<c_void>()) };
    if raw < 0 {
        return Ok(None);
    }

    // SAFETY: raw is an open listening socket owned by us now.
    let std_listener = unsafe { std::os::unix::net::UnixListener::from_raw_fd(raw) };
    std_listener.set_nonblocking(true)?;
    Ok(Some(UnixListener::from_std(std_listener)?))
}

/// Non-macOS platforms have no launchd, so there is never an inherited
/// listener.
#[cfg(not(target_os = "macos"))]
pub fn activated_socket(_name: &str) -> io::Result<Option<UnixListener>> {
    Ok(None)
}

/// Serves `server` on `listener` forever: one rmcp session per accepted
/// connection (clones share the same inner server state), and every peer is
/// checked against `expected_uid` before its stream is handed to rmcp.
///
/// `peer_uid_of` is the credential lookup, injectable so tests on Linux can
/// prove the refusal path without root (they pass a test double that reports
/// a foreign uid; production passes [`peer_uid`]).
pub async fn serve_listener<F>(
    listener: UnixListener,
    server: crate::MacosServer,
    expected_uid: u32,
    peer_uid_of: F,
) -> io::Result<()>
where
    F: Fn(&UnixStream) -> io::Result<u32> + Send + Sync + 'static,
{
    loop {
        let (stream, _addr) = listener.accept().await?;
        let uid = match peer_uid_of(&stream) {
            Ok(uid) => uid,
            Err(e) => {
                eprintln!("mcp-macosd: refusing connection: peer credentials unavailable ({e})");
                continue;
            }
        };
        if !peer_allowed(uid, expected_uid) {
            eprintln!(
                "mcp-macosd: refusing connection from uid {uid} (daemon runs as uid {expected_uid})"
            );
            drop(stream);
            continue;
        }
        let server = server.clone();
        tokio::spawn(async move {
            match rmcp::serve_server(server, stream).await {
                Ok(running) => {
                    let _ = running.waiting().await;
                }
                Err(e) => eprintln!("mcp-macosd: session initialization failed: {e}"),
            }
        });
    }
}

/// Server construction inputs shared by the stdio binary and the daemon
/// binary.
#[derive(Clone, Debug, Default)]
pub struct StartupOptions {
    pub state_dir: Option<PathBuf>,
    pub tools: Option<String>,
    pub mail_folders: Option<String>,
    pub mail_default_from: Option<String>,
    pub messages_chat_db: Option<String>,
}

/// Builds the configured [`crate::MacosServer`] exactly as `mcp-macos` always
/// has: state dir creation, tool-group trimming, config + policy load,
/// Messages source resolution, Mail folder enumeration (degrading to an open
/// scope with a warning when Mail cannot be reached) and the warning stream
/// on stderr.
pub async fn assemble(opts: StartupOptions) -> anyhow::Result<crate::MacosServer> {
    use personai_core::macos::JxaTransport;

    let state_dir = opts.state_dir.unwrap_or_else(default_state_dir);
    std::fs::create_dir_all(&state_dir)?;
    let enabled = match opts.tools.as_deref() {
        Some(csv) => crate::EnabledTools::parse(csv).map_err(anyhow::Error::msg)?,
        None => match std::env::var("MCP_MACOS_TOOLS") {
            Ok(csv) => crate::EnabledTools::parse(&csv).map_err(anyhow::Error::msg)?,
            Err(_) => crate::EnabledTools::all(),
        },
    };

    let cfg = state_dir.join("mcp-macos.json");
    let (policy, server_cfg, mut warns) = crate::policy::MailPolicy::load_with_config(
        opts.mail_folders.as_deref(),
        opts.mail_default_from.as_deref(),
        &cfg,
    );

    // Messages history source: CLI > env > config > live chat.db.
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let env_chat_db = std::env::var(crate::messages_source::ENV_CHAT_DB).ok();
    let (messages_source, mwarns) = crate::messages_source::MessagesSource::resolve(
        opts.messages_chat_db.as_deref(),
        env_chat_db.as_deref(),
        server_cfg.messages_chat_db.as_deref(),
        home.as_deref(),
    );
    warns.extend(mwarns);
    if messages_source.is_mirror {
        match messages_source.data_as_of() {
            Some(as_of) if !as_of.is_empty() => eprintln!(
                "messages: reading mirror {} (as of {as_of})",
                messages_source.db_path
            ),
            _ => eprintln!(
                "messages: reading mirror {} (no snapshot age available)",
                messages_source.db_path
            ),
        }
        if !std::path::Path::new(&messages_source.db_path).exists() {
            warns.push(format!(
                "messages: mirror not found at {} — messages_read will error until the custodian writes it",
                messages_source.db_path
            ));
        }
    }

    // Degraded mode: if Mail cannot be reached at startup (app closed, TCC
    // denial, …), warn and fall back to an open scope instead of exiting.
    // The server stays usable — non-mail groups are unaffected, and mail
    // tools run without a configured allowlist until restart.
    let mut transport = JxaTransport;
    let scope = match enumerate_folders(&mut transport).await {
        Ok(live) => {
            let (scope, vw) = crate::policy::EffectiveScope::validate(&policy, &live);
            warns.extend(vw);
            scope
        }
        Err(err) => {
            eprintln!(
                "warning: Mail folder enumeration failed ({err}); starting in degraded \
                 mode with an open mail scope"
            );
            crate::policy::EffectiveScope::open()
        }
    };
    for w in &warns {
        eprintln!("warning: {w}");
    }

    Ok(crate::MacosServer::new_with_tools_and_source(
        state_dir,
        enabled,
        policy,
        scope,
        messages_source,
    ))
}

/// Enumerates every Mail account's name together with its mailbox names in
/// one JXA call:
/// `(() => { const M = Application('Mail'); return M.accounts().map(a =>
///   ({ n: a.name(), b: a.mailboxes().map(m => m.name()) })); })()`.
async fn enumerate_folders(
    t: &mut personai_core::macos::JxaTransport,
) -> Result<Vec<(String, Vec<String>)>, personai_core::macos::AppleError> {
    use personai_core::macos::{AppleError, run_jxa_json};
    use serde_json::Value;

    let v = run_jxa_json(
        t,
        "(() => { const M = Application('Mail'); \
         return M.accounts().map(a => ({ n: a.name(), b: a.mailboxes().map(m => m.name()) })); \
         })()",
    )
    .await?;
    if !v.is_array() {
        return Err(AppleError::Parse(
            "folder enumeration did not return an array".to_string(),
        ));
    }
    let Value::Array(accounts) = v else {
        unreachable!("checked is_array above");
    };
    let mut live = Vec::with_capacity(accounts.len());
    for account in accounts {
        let Some(name) = account.get("n").and_then(Value::as_str) else {
            continue;
        };
        let mailboxes = account
            .get("b")
            .and_then(Value::as_array)
            .map(|mailboxes| {
                mailboxes
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        live.push((name.to_string(), mailboxes));
    }
    Ok(live)
}
