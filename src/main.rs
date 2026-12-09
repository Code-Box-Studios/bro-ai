use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bro::apps::DesktopApps;
use bro::config::{Config, paths};
use bro::dispatch::dispatch;
use bro::intent::{Intent, parse};
use bro::spotify::auth::{Auth, TokenStore, login};
use bro::spotify::http_client;
use bro::spotify::mpris::Mpris;
use bro::spotify::music::SpotifyMusic;
use bro::spotify::web::WebApi;
use bro::tts::Piper;
use bro::wake::strip_wake_word;
use clap::{Parser, Subcommand};

const ACCOUNTS_BASE: &str = "https://accounts.spotify.com";
const API_BASE: &str = "https://api.spotify.com/v1";

#[derive(Parser)]
#[command(name = "bro", about = "Offline voice assistant daemon")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the voice assistant daemon
    Run {
        /// Feed a WAV file instead of the microphone
        #[arg(long)]
        input_wav: Option<PathBuf>,
    },
    /// Execute a single text command
    Do {
        /// Command text
        text: String,
        /// Suppress spoken output
        #[arg(long)]
        quiet: bool,
    },
    /// Set up bro or an integration
    Setup {
        /// Integration to set up
        #[arg(value_enum)]
        target: Option<SetupTarget>,
    },
}

#[derive(Clone, clap::ValueEnum)]
enum SetupTarget {
    Spotify,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let code = match cli.command {
        Command::Do { text, quiet } => run_do(&text, quiet).await,
        Command::Setup {
            target: Some(SetupTarget::Spotify),
        } => setup_spotify().await,
        Command::Run { .. } | Command::Setup { target: None } => {
            eprintln!("not implemented yet");
            1
        }
    };
    std::process::exit(code);
}

fn load_config() -> anyhow::Result<Config> {
    Config::load(&Config::default_path())
}

fn token_store() -> TokenStore {
    TokenStore {
        path: paths().config_dir.join("spotify_token.json"),
    }
}

async fn run_do(text: &str, quiet: bool) -> i32 {
    match do_command(text).await {
        Ok(reply) => {
            println!("{reply}");
            if !quiet && let Err(e) = speak(&reply).await {
                eprintln!("bro: could not speak the reply: {e:#}");
            }
            0
        }
        Err(e) => {
            eprintln!("bro: {e:#}");
            1
        }
    }
}

async fn speak(reply: &str) -> anyhow::Result<()> {
    Piper::from_paths(&paths())?.speak(reply).await
}

async fn do_command(text: &str) -> anyhow::Result<String> {
    let command = strip_wake_word(text).unwrap_or_else(|| text.to_string());
    let intent = parse(&command);
    if intent == Intent::Unknown {
        return Ok("(not a command)".to_string());
    }
    let config = load_config()?;
    let apps = Arc::new(DesktopApps::new(config.app_aliases));
    let web = config.spotify_client_id.map(|client_id| {
        let auth = Auth::new(
            http_client(),
            ACCOUNTS_BASE.to_string(),
            client_id,
            token_store(),
        );
        WebApi::new(API_BASE.to_string(), auth)
    });
    let mpris = Mpris::new("org.mpris.MediaPlayer2.spotify").await?;
    let music = SpotifyMusic::new(mpris, web, apps.clone(), Duration::from_secs(10));
    Ok(dispatch(&intent, apps.as_ref(), &music)
        .await
        .unwrap_or_else(|| "(not a command)".to_string()))
}

async fn setup_spotify() -> i32 {
    let config = match load_config() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("bro: {e:#}");
            return 1;
        }
    };
    let Some(client_id) = config.spotify_client_id else {
        eprintln!(
            "bro: set spotify_client_id in ~/.config/bro/config.toml first. \
             See the \"Spotify developer app\" section of the README."
        );
        return 1;
    };
    match login(
        ACCOUNTS_BASE,
        &client_id,
        config.spotify_redirect_port,
        &token_store(),
    )
    .await
    {
        Ok(()) => {
            println!("Spotify connected.");
            0
        }
        Err(e) => {
            eprintln!("bro: {e:#}");
            1
        }
    }
}
