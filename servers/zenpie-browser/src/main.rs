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
    #[command(about = "Run the persistent HTTP MCP and browser WebSocket relay daemon")]
    Serve {
        #[arg(long, env = "ZENPIE_BROWSER_LISTEN", default_value = DEFAULT_LISTEN_ADDR)]
        listen: SocketAddr,

        #[arg(long, env = "ZENPIE_BROWSER_PUBLIC_URL")]
        public_url: Option<String>,

        #[arg(long, env = "ZENPIE_BROWSER_KEY")]
        key: Option<String>,

        #[arg(long, env = "ZENPIE_BROWSER_MCP_TOKEN")]
        mcp_token: Option<String>,

        #[arg(long, env = "ZENPIE_BROWSER_UPLOAD_ROOT")]
        upload_root: Option<PathBuf>,
    },

    #[command(about = "Run as a stdio JSON-RPC MCP server")]
    Mcp {
        #[arg(
            long,
            env = "ZENPIE_BROWSER_GATEWAY",
            default_value = "http://127.0.0.1:3627"
        )]
        gateway: String,

        #[arg(long, env = "ZENPIE_BROWSER_MCP_TOKEN")]
        mcp_token: Option<String>,

        #[arg(long)]
        no_auto_spawn: bool,
    },

    #[command(about = "Install the unpacked Chromium MV3 extension folder or export a .zip bundle")]
    Setup {
        #[arg(long)]
        dir: Option<PathBuf>,

        #[arg(long)]
        zip: Option<PathBuf>,

        #[arg(long, env = "ZENPIE_BROWSER_GATEWAY", default_value = DEFAULT_WS_URL)]
        gateway: String,

        #[arg(long, env = "ZENPIE_BROWSER_KEY", default_value = "")]
        key: String,

        #[arg(long)]
        no_reveal: bool,
    },

    #[command(about = "Check whether zenpie-browser serve is running and list connected browsers")]
    Status {
        #[arg(
            long,
            env = "ZENPIE_BROWSER_GATEWAY",
            default_value = "http://127.0.0.1:3627"
        )]
        gateway: String,

        #[arg(long, env = "ZENPIE_BROWSER_MCP_TOKEN")]
        mcp_token: Option<String>,
    },

    #[command(hide = true)]
    Daemonize {
        #[arg(long)]
        listen: SocketAddr,

        #[arg(long, env = "ZENPIE_BROWSER_MCP_TOKEN")]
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
            upload_root,
        } => {
            run_server(ServerConfig {
                listen,
                public_url,
                key,
                mcp_token,
                upload_root,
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
