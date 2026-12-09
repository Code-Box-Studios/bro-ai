use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::bail;
use bro::apps::DesktopApps;
use bro::audio::capture::{spawn_capture, wav_frames};
use bro::audio::duck::Ducker;
use bro::config::{Config, Paths, paths};
use bro::dispatch::{FIXED_REPLIES, dispatch};
use bro::intent::{Intent, parse};
use bro::overlay::{AlreadyRunning, DbusOverlay, NoopOverlay, Overlay, OverlayState};
use bro::pipeline::{
    CommandHandler, Engines, PipelineOptions, TURN_TIMEOUT, run_pipeline, shut_down,
};
use bro::settings;
use bro::setup::{ACCOUNTS_BASE, run_setup};
use bro::spotify::auth::{Auth, TokenStore};
use bro::spotify::http_client;
use bro::spotify::mpris::Mpris;
use bro::spotify::music::SpotifyMusic;
use bro::spotify::web::WebApi;
use bro::stt::vosk::VoskModel;
use bro::stt::whisper::{Whisper, initial_prompt};
use bro::tts::Piper;
use bro::wake::{WakeTimings, strip_wake_word};
use clap::{Parser, Subcommand};
use tokio::signal::unix::{SignalKind, signal};
use tracing_subscriber::filter::{EnvFilter, LevelFilter};

const API_BASE: &str = "https://api.spotify.com/v1";
const SPOTIFY_MPRIS: &str = "org.mpris.MediaPlayer2.spotify";
/// How long `play` waits for Spotify's device after launching it.
const DEVICE_WAIT: Duration = Duration::from_secs(10);
const VOSK_MODEL: &str = "vosk-model-small-en-us-0.15";
const MAX_WHISPER_THREADS: usize = 8;
/// The echo-cancelled mic that `bro setup` installs.
const AEC_SOURCE: &str = "bro-aec-source";
/// How long the answer stays on the overlay after bro stops speaking.
const ANSWER_LINGER: Duration = Duration::from_secs(2);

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
        /// Feed a WAV file (16 kHz mono 16-bit) instead of the microphone; it
        /// never ducks Spotify
        #[arg(long)]
        input_wav: Option<PathBuf>,
        /// Do not speak replies
        #[arg(long)]
        no_speak: bool,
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
    /// Show bro's settings and state
    Status {
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Change bro's settings
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Set one key in the config file, keeping its comments and other keys
    Set { key: String, value: String },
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
        Command::Run {
            input_wav,
            no_speak,
        } => run(input_wav, !no_speak).await,
        Command::Setup { target } => {
            let only_spotify = target.is_some();
            match run_setup(only_spotify).await {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("bro: {e:#}");
                    1
                }
            }
        }
        Command::Status { json } => run_status(json),
        Command::Config {
            action: ConfigAction::Set { key, value },
        } => match settings::set_value(&Config::default_path(), &key, &value) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("bro: {e:#}");
                1
            }
        },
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

/// A multi-line message on one line, so `key: value` output stays one line per key.
fn one_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

/// `bro status`: always exits 0; a broken config shows up as `config_error`.
fn run_status(json: bool) -> i32 {
    let status = settings::status(
        &Config::default_path(),
        &token_store().path,
        &settings::unit_path(),
    );
    if json {
        match serde_json::to_string(&status) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("bro: {e}");
                return 1;
            }
        }
    } else {
        println!("config_path: {}", status.config_path);
        println!(
            "config_error: {}",
            status
                .config_error
                .as_deref()
                .map_or("none".into(), one_line)
        );
        println!("echo_cancel: {}", status.echo_cancel);
        println!("whisper_model: {}", status.whisper_model);
        println!("duck_level: {}", status.duck_level);
        println!(
            "spotify_client_id: {}",
            status.spotify_client_id.as_deref().unwrap_or("none")
        );
        println!("spotify_connected: {}", status.spotify_connected);
        println!("service_installed: {}", status.service_installed);
    }
    0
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
    let commands = Commands::new(&load_config()?).await?;
    Ok(commands
        .handle(intent)
        .await
        .unwrap_or_else(|| "(not a command)".to_string()))
}

/// Runs intents against the installed apps and Spotify, for `bro do` and
/// `bro run`.
struct Commands {
    apps: Arc<DesktopApps>,
    music: SpotifyMusic<DesktopApps>,
}

impl Commands {
    async fn new(config: &Config) -> anyhow::Result<Self> {
        let apps = Arc::new(DesktopApps::new(config.app_aliases.clone()));
        let web = config.spotify_client_id.clone().map(|client_id| {
            let auth = Auth::new(
                http_client(),
                ACCOUNTS_BASE.to_string(),
                client_id,
                token_store(),
            );
            WebApi::new(API_BASE.to_string(), auth)
        });
        let mpris = Mpris::new(SPOTIFY_MPRIS).await?;
        let music = SpotifyMusic::new(mpris, web, apps.clone(), DEVICE_WAIT);
        Ok(Self { apps, music })
    }
}

impl CommandHandler for Commands {
    fn handle(&self, intent: Intent) -> impl Future<Output = Option<String>> + Send {
        async move { dispatch(&intent, self.apps.as_ref(), &self.music).await }
    }
}

async fn run(input_wav: Option<PathBuf>, speak: bool) -> i32 {
    init_tracing();
    match listen(input_wav, speak).await {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("bro: {e:#}");
            exit_code(&e)
        }
    }
}

/// `bro run`'s exit status for a failure.
fn exit_code(error: &anyhow::Error) -> i32 {
    if error.is::<AlreadyRunning>() {
        AlreadyRunning::EXIT_CODE
    } else {
        1
    }
}

/// Logs to stderr at info, or as `RUST_LOG` says; plain text for the journal.
fn init_tracing() {
    let filter = EnvFilter::builder()
        .with_default_directive(LevelFilter::INFO.into())
        .from_env_lossy();
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();
}

/// `bro run`: listens to the mic until stopped, or to a WAV file until it ends.
async fn listen(input_wav: Option<PathBuf>, speak: bool) -> anyhow::Result<()> {
    let paths = paths();
    let config = load_config()?;
    let wav = input_wav.as_deref().map(wav_frames).transpose()?;
    // Claiming the bus name first keeps a second instance from touching the
    // first one's ducking state below.
    let overlay = connect_overlay().await?;
    // Hides an overlay left showing by a bro that crashed or was killed.
    overlay.state(OverlayState::Idle);
    // A WAV run never touches Spotify's volume.
    let ducker = match wav {
        Some(_) => None,
        None => {
            let mut ducker = Ducker::new(config.duck_level, paths.state_dir.join("duck.json"));
            // Puts back a level an earlier run left ducked.
            if let Err(e) = ducker.restore() {
                tracing::warn!("could not restore Spotify's volume: {e:#}");
            }
            Some(Arc::new(Mutex::new(ducker)))
        }
    };
    let (vosk, whisper) = load_models(&paths, &config.whisper_model).await?;
    let tts = if speak {
        let tts = Piper::from_paths(&paths)?;
        // The fixed replies then never wait for piper.
        let warm = tts.clone();
        tokio::spawn(async move { warm.prewarm(FIXED_REPLIES).await });
        Some(tts)
    } else {
        None
    };
    let commands = Commands::new(&config).await?;
    let engines = Engines {
        vosk,
        whisper,
        prompt: initial_prompt(&commands.apps.names()),
    };
    let frames = match wav {
        Some(frames) => frames,
        None if config.echo_cancel => spawn_capture(Some(AEC_SOURCE.to_string())),
        None => spawn_capture(config.mic_source.clone()),
    };
    let opts = PipelineOptions {
        vad_threshold: config.vad_threshold,
        timings: WakeTimings::default(),
        speak,
        answer_linger: ANSWER_LINGER,
        turn_timeout: TURN_TIMEOUT,
    };
    tracing::info!("listening");
    let pipeline = run_pipeline(
        frames,
        engines,
        Arc::new(commands),
        overlay.clone(),
        ducker.clone(),
        tts,
        opts,
    );
    tokio::select! {
        result = pipeline => result,
        signal = stop_signal() => {
            tracing::info!("{signal}: stopping");
            tokio::task::spawn_blocking(move || shut_down(overlay.as_ref(), ducker.as_deref()))
                .await?;
            Ok(())
        }
    }
}

/// Resolves on SIGTERM (`systemctl stop`, logging out) or SIGINT (Ctrl+C).
async fn stop_signal() -> &'static str {
    match signal(SignalKind::terminate()) {
        Ok(mut term) => tokio::select! {
            _ = term.recv() => "SIGTERM",
            Ok(()) = tokio::signal::ctrl_c() => "SIGINT",
        },
        Err(e) => {
            tracing::warn!("cannot watch for SIGTERM: {e}");
            match tokio::signal::ctrl_c().await {
                Ok(()) => "SIGINT",
                Err(_) => std::future::pending().await,
            }
        }
    }
}

/// The D-Bus overlay, or a silent one when the session bus is unusable. A
/// second bro is refused.
async fn connect_overlay() -> anyhow::Result<Arc<dyn Overlay>> {
    match tokio::task::spawn_blocking(DbusOverlay::connect).await? {
        Ok(overlay) => Ok(Arc::new(overlay)),
        Err(e) if e.is::<AlreadyRunning>() => Err(e),
        Err(e) => {
            tracing::warn!("no overlay: {e:#}");
            Ok(Arc::new(NoopOverlay))
        }
    }
}

/// Loads Vosk and the configured Whisper model, `ggml-{whisper_model}.bin`.
async fn load_models(
    paths: &Paths,
    whisper_model: &str,
) -> anyhow::Result<(Arc<VoskModel>, Arc<Whisper>)> {
    let vosk_dir = paths.models_dir.join(VOSK_MODEL);
    let whisper_file = paths.models_dir.join(format!("ggml-{whisper_model}.bin"));
    for model in [&vosk_dir, &whisper_file] {
        if !model.exists() {
            bail!(
                "model not found at {} (run scripts/fetch-deps.sh)",
                model.display()
            );
        }
    }
    let threads =
        std::thread::available_parallelism().map_or(4, |n| n.get().min(MAX_WHISPER_THREADS)) as i32;
    tokio::task::spawn_blocking(move || {
        let vosk = VoskModel::load(&vosk_dir)?;
        let whisper = Whisper::load(&whisper_file, threads)?;
        Ok((vosk, Arc::new(whisper)))
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_joins_lines_and_drops_blanks() {
        assert_eq!(one_line("bad toml\n\n  at line 3\n"), "bad toml; at line 3");
        assert_eq!(one_line("single"), "single");
    }

    #[test]
    fn a_second_bro_exits_with_its_own_status() {
        let taken = anyhow::Error::from(AlreadyRunning);
        assert_eq!(exit_code(&taken), 3);
        assert_eq!(exit_code(&taken.context("starting")), 3);
        assert_eq!(exit_code(&anyhow::anyhow!("no model")), 1);
    }
}
