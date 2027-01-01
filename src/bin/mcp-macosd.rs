//! mcp-macosd binary: the grant-scoped long-running server.
//!
//! Started by launchd from a signed .app bundle (ProgramArguments into the
//! bundle) so its TCC grants attach to the bundle's own identity rather than
//! to a terminal. Serves the same MCP server as `mcp-macos` over
//! <state_dir>/mcp-macos.sock (0600, parent dir 0700, peer uid checked);
//! `mcp-macos --daemon` proxies a stdio client to it.

use clap::Parser;
use mcp_macos::daemon::{self, StartupOptions};

#[derive(Parser)]
#[command(
    name = "mcp-macosd",
    about = "Grant-scoped MCP daemon for Apple Mail, Messages, Calendar, Notifications and Clipboard",
    version
)]
struct Cli {
    /// State directory (token store + socket). Default: ~/.personai/state
    #[arg(long)]
    state_dir: Option<std::path::PathBuf>,
    /// Comma-separated tool groups to expose
    /// (mail,messages,calendar,notifications,clipboard). Default: all.
    #[arg(long)]
    tools: Option<String>,
    /// Comma-separated mail folder allowlist as "Account/Mailbox" entries.
    #[arg(long)]
    mail_folders: Option<String>,
    /// Default sender identity for mail_send ("Name" or email address).
    #[arg(long)]
    mail_default_from: Option<String>,
    /// Alternate Messages SQLite database (e.g. the custodian mirror).
    #[arg(long)]
    messages_chat_db: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let state_dir = cli
        .state_dir
        .clone()
        .unwrap_or_else(daemon::default_state_dir);

    let server = daemon::assemble(StartupOptions {
        state_dir: Some(state_dir.clone()),
        tools: cli.tools,
        mail_folders: cli.mail_folders,
        mail_default_from: cli.mail_default_from,
        messages_chat_db: cli.messages_chat_db,
    })
    .await?;

    // launchd Sockets recipe: the listener is inherited via
    // launch_activate_socket("Listener", …) (fd is not 0); direct runs bind
    // <state_dir>/mcp-macos.sock themselves.
    let listener = match daemon::activated_socket(daemon::LAUNCHD_SOCKET_NAME)? {
        Some(listener) => {
            eprintln!(
                "mcp-macosd: serving launchd socket '{}' as uid {}",
                daemon::LAUNCHD_SOCKET_NAME,
                daemon::current_uid()
            );
            listener
        }
        None => {
            let path = daemon::socket_path(&state_dir);
            let listener = daemon::bind_socket(&path)?;
            eprintln!(
                "mcp-macosd: listening on {} as uid {}",
                path.display(),
                daemon::current_uid()
            );
            listener
        }
    };

    daemon::serve_listener(listener, server, daemon::current_uid(), daemon::peer_uid).await?;
    Ok(())
}
