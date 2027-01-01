//! mcp-macos binary: serves the MCP server over stdio (today's default), or
//! proxies stdio to the grant-scoped `mcp-macosd` daemon with `--daemon`.

use clap::Parser;
use mcp_macos::daemon::{ENV_TRANSPORT, StartupOptions};
use rmcp::ServiceExt;
use rmcp::transport::io::stdio;

#[derive(Parser)]
#[command(
    name = "mcp-macos",
    about = "MCP server exposing Apple Mail, Messages, Calendar, Notifications and Clipboard",
    version
)]
struct Cli {
    /// State directory (token store). Default: ~/.personai/state
    #[arg(long)]
    state_dir: Option<std::path::PathBuf>,
    /// Comma-separated tool groups to expose
    /// (mail,messages,calendar,notifications,clipboard). Default: all.
    #[arg(long)]
    tools: Option<String>,
    /// Comma-separated mail folder allowlist as "Account/Mailbox" entries.
    /// Overrides the config file's mail.folders_allow.
    #[arg(long)]
    mail_folders: Option<String>,
    /// Default sender identity for mail_send ("Name" or email address).
    /// Overrides the config file's mail.default_from.
    #[arg(long)]
    mail_default_from: Option<String>,
    /// Path to an alternate Messages SQLite database — typically the
    /// custodian mirror at ~/.personai/state/chat/mirror.db, read as a
    /// plain file with no TCC grant. Precedence: this flag > the
    /// MCP_MACOS_CHAT_DB env var > messages.chat_db in
    /// state_dir/mcp-macos.json > default ~/Library/Messages/chat.db.
    #[arg(long)]
    messages_chat_db: Option<String>,
    /// Proxy stdio to the running grant-scoped daemon (`mcp-macosd`) over
    /// <state_dir>/mcp-macos.sock instead of serving in-process. The daemon
    /// (started by launchd from a signed .app bundle) owns the TCC grants;
    /// this process holds none. Server flags above are ignored in this mode.
    #[arg(long)]
    daemon: bool,
    /// Answer a pending read approval: --answer <approval_id> <decision>,
    /// decision one of allow_once | always_allow | deny. Writes the answer
    /// file the server reads on re-invocation, prints the result, and exits.
    #[arg(long, num_args = 2, value_names = ["APPROVAL_ID", "DECISION"])]
    answer: Option<Vec<String>>,
    /// List pending read approvals (requests with no answer yet) as JSON
    /// and exit.
    #[arg(long)]
    pending: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let state_dir = cli
        .state_dir
        .clone()
        .unwrap_or_else(mcp_macos::daemon::default_state_dir);

    if let Some(pair) = cli.answer.as_deref() {
        let (id, decision_raw) = (pair[0].as_str(), pair[1].as_str());
        let Some(decision) = mcp_macos::approver::Decision::parse(decision_raw) else {
            eprintln!(
                "error: unknown decision {decision_raw:?} (expected allow_once | always_allow | deny)"
            );
            std::process::exit(1);
        };
        match mcp_macos::approver::FileApprover::write_answer_in(
            &state_dir.join("approvals"),
            id,
            decision,
        ) {
            Ok(path) => {
                println!(
                    "{}",
                    serde_json::json!({
                        "status": "answered",
                        "approval_id": id,
                        "decision": decision.as_str(),
                        "answer_file": path.display().to_string(),
                    })
                );
                return Ok(());
            }
            Err(e) => {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
    }
    if cli.pending {
        let approver = mcp_macos::approver::FileApprover::new(state_dir.join("approvals"));
        println!(
            "{}",
            serde_json::json!({ "pending": approver.list_pending() })
        );
        return Ok(());
    }

    let env_transport = std::env::var(ENV_TRANSPORT).ok();
    let (use_socket, transport_warning) =
        mcp_macos::daemon::wants_socket(cli.daemon, env_transport.as_deref());
    if let Some(w) = transport_warning {
        eprintln!("warning: {w}");
    }

    if use_socket {
        if cli.daemon
            && (cli.tools.is_some()
                || cli.mail_folders.is_some()
                || cli.mail_default_from.is_some()
                || cli.messages_chat_db.is_some())
        {
            eprintln!(
                "warning: --daemon proxies to the running daemon; --tools/--mail-*/--messages-chat-db \
                 are configured on the daemon side and are ignored here"
            );
        }
        let socket = mcp_macos::daemon::socket_path(&state_dir);
        return match mcp_macos::proxy::connect(&socket).await {
            Ok(stream) => {
                match mcp_macos::proxy::pipe(tokio::io::stdin(), tokio::io::stdout(), stream).await
                {
                    Ok(mcp_macos::proxy::ProxyEnd::ClientClosed) => Ok(()),
                    Ok(mcp_macos::proxy::ProxyEnd::DaemonClosed) => {
                        eprintln!(
                            "mcp-macos: the daemon closed the socket while this client was still connected ({})",
                            socket.display()
                        );
                        eprintln!(
                            "mcp-macos: restart it with packaging/install-daemon.sh (or: launchctl kickstart -k gui/$UID/com.dkat.mcp-macosd)"
                        );
                        std::process::exit(1);
                    }
                    Err(e) => {
                        eprintln!("{}", mcp_macos::proxy::connection_lost_message(&socket, &e));
                        std::process::exit(1);
                    }
                }
            }
            Err(e) => {
                eprintln!("{}", mcp_macos::proxy::not_running_message(&socket));
                eprintln!("mcp-macos: ({e})");
                std::process::exit(2);
            }
        };
    }

    let server = mcp_macos::daemon::assemble(StartupOptions {
        state_dir: Some(state_dir),
        tools: cli.tools,
        mail_folders: cli.mail_folders,
        mail_default_from: cli.mail_default_from,
        messages_chat_db: cli.messages_chat_db,
    })
    .await?;
    let running = server.serve(stdio()).await?;
    running.waiting().await?;
    Ok(())
}
