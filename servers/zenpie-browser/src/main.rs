//! CLI entrypoint for `zenpie-browser`:
//! - `zenpie-browser serve`: runs the persistent HTTP/WebSocket browser relay & MCP server.
//! - `zenpie-browser mcp`: runs the concurrent stdio MCP bridge (auto-starting `serve` if needed).
//! - `zenpie-browser setup`: unpacks the Chromium MV3 extension to `~/ZenPie Browser Extension` or a `.zip`.
//! - `zenpie-browser status`: prints daemon and connected-browser status.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use zenpie_browser::ext::{
    DEFAULT_WS_URL, EXT_ID, build_extension_zip, bundled_version, default_extension_dir,
    reveal_in_file_manager, write_extension_dir,
};
use zenpie_browser::mcp::{DEFAULT_LISTEN_ADDR, ServerConfig, run_server};
use zenpie_browser::stdio::{
    StdioConfig, build_http_client, parse_loopback_listen_addr, query_healthz, run_daemonize_stage,
    run_stdio,
};

#[derive(Debug, Parser)]
#[command(
    name = "zenpie-browser",
    version,
    about = "Standalone pure-Rust browser MCP server and Chromium MV3 extension relay for ZenPie"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run the persistent HTTP MCP & browser WebSocket relay daemon (`127.0.0.1:3627`).
    Serve {
        /// Local TCP address to listen on.
        #[arg(long, env = "ZENPIE_BROWSER_LISTEN", default_value = DEFAULT_LISTEN_ADDR)]
        listen: SocketAddr,

        /// External base URL advertised in recording download links and extension auto-refresh.
        #[arg(long, env = "ZENPIE_BROWSER_PUBLIC_URL")]
        public_url: Option<String>,

        /// Access key required for remote/non-loopback browser extension WebSocket connections.
        #[arg(long, env = "ZENPIE_BROWSER_KEY")]
        key: Option<String>,

        /// Optional Bearer token required on `POST /mcp` and `GET /healthz`.
        #[arg(long, env = "ZENPIE_BROWSER_MCP_TOKEN")]
        mcp_token: Option<String>,
    },

    /// Run as a stdio JSON-RPC MCP server (auto-spawns `zenpie-browser serve` in the background on loopback).
    Mcp {
        /// HTTP base URL of the running `zenpie-browser serve` daemon.
        #[arg(
            long,
            env = "ZENPIE_BROWSER_GATEWAY",
            default_value = "http://127.0.0.1:3627"
        )]
        gateway: String,

        /// Optional Bearer token sent to `POST /mcp`.
        #[arg(long, env = "ZENPIE_BROWSER_MCP_TOKEN")]
        mcp_token: Option<String>,

        /// Disable automatic background startup of `zenpie-browser serve` when `/healthz` is unreachable.
        #[arg(long)]
        no_auto_spawn: bool,
    },

    /// Install the unpacked Chromium MV3 extension folder (or export a `.zip` bundle).
    Setup {
        /// Destination directory for the unpacked extension (defaults to `~/ZenPie Browser Extension`).
        #[arg(long)]
        dir: Option<PathBuf>,

        /// Write a `.zip` archive to this path instead of unpacking a folder (useful for remote/Docker setups).
        #[arg(long)]
        zip: Option<PathBuf>,

        /// Relay WebSocket or HTTP URL baked into `config.js`.
        #[arg(long, env = "ZENPIE_BROWSER_GATEWAY", default_value = DEFAULT_WS_URL)]
        gateway: String,

        /// Optional remote access key baked into `config.js`.
        #[arg(long, env = "ZENPIE_BROWSER_KEY", default_value = "")]
        key: String,

        /// Do not open the unpacked extension folder in Finder / Explorer / xdg-open.
        #[arg(long)]
        no_reveal: bool,
    },

    /// Check whether `zenpie-browser serve` is running and list connected browsers.
    Status {
        /// HTTP base URL of the `zenpie-browser serve` daemon.
        #[arg(
            long,
            env = "ZENPIE_BROWSER_GATEWAY",
            default_value = "http://127.0.0.1:3627"
        )]
        gateway: String,

        /// Optional Bearer token for `/healthz`.
        #[arg(long, env = "ZENPIE_BROWSER_MCP_TOKEN")]
        mcp_token: Option<String>,
    },

    /// Internal detached-daemon launcher stage used by `zenpie-browser mcp`.
    #[command(hide = true)]
    Daemonize {
        #[arg(long)]
        listen: SocketAddr,
        #[arg(long)]
        mcp_token: Option<String>,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match execute(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("zenpie-browser: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn execute(cli: Cli) -> Result<(), String> {
    match cli.command {
        Commands::Serve {
            listen,
            public_url,
            key,
            mcp_token,
        } => {
            run_server(ServerConfig {
                listen,
                public_url,
                key,
                mcp_token,
            })
            .await
        }
        Commands::Mcp {
            gateway,
            mcp_token,
            no_auto_spawn,
        } => {
            let listen_if_spawn = parse_loopback_listen_addr(&gateway);
            run_stdio(StdioConfig {
                gateway_http_url: gateway,
                listen_if_spawn,
                mcp_token,
                auto_spawn: !no_auto_spawn,
            })
            .await
        }
        Commands::Setup {
            dir,
            zip,
            gateway,
            key,
            no_reveal,
        } => {
            if let Some(zip_path) = zip {
                let bytes = build_extension_zip(&gateway, &key)
                    .map_err(|e| format!("failed to build extension zip: {e}"))?;
                zenpie_x::atomic_write(&zip_path, &bytes)
                    .map_err(|e| format!("failed to write {}: {e}", zip_path.display()))?;
                println!(
                    "Wrote ZenPie Browser extension v{} (ID: {EXT_ID}) archive to {}",
                    bundled_version(),
                    zip_path.display()
                );
                return Ok(());
            }
            let target_dir = dir.or_else(default_extension_dir).ok_or_else(|| {
                "could not determine home directory; pass --dir <path>".to_string()
            })?;
            write_extension_dir(&target_dir, &gateway, &key)
                .map_err(|e| format!("failed to write {}: {e}", target_dir.display()))?;
            if !no_reveal {
                reveal_in_file_manager(&target_dir);
            }
            println!(
                "ZenPie Browser extension v{} (ID: {EXT_ID}) installed to:\n  {}\n\nNext steps:\n  1. Open chrome://extensions (or edge://extensions)\n  2. Enable \"Developer mode\" (top-right)\n  3. Click \"Load unpacked\" and select the folder above",
                bundled_version(),
                target_dir.display()
            );
            Ok(())
        }
        Commands::Status { gateway, mcp_token } => {
            let client = build_http_client(Duration::from_secs(2))?;
            let val = query_healthz(&client, &gateway, mcp_token.as_deref()).await?;
            let pretty = serde_json::to_string_pretty(&val).map_err(|e| e.to_string())?;
            println!("{pretty}");
            Ok(())
        }
        Commands::Daemonize { listen, mcp_token } => {
            run_daemonize_stage(listen, mcp_token.as_deref())
        }
    }
}
