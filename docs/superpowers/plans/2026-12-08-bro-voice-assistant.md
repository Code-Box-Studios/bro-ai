# bro Voice Assistant Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build `bro`, an always-on Rust daemon that wakes when an utterance starts with "bro", opens apps and controls Spotify by voice, answers with a local voice, and drives a Siri-style GNOME Shell overlay.

**Architecture:** One Rust crate (`bro`, lib + bin) holds pure, unit-tested logic: the intent parser, wake gates, reply templates, app matching and Spotify play planning. Thin adapters wrap the outside world: `pw-record`/`pw-play`/`pactl` subprocesses, Vosk, whisper.cpp, Piper, D-Bus (MPRIS and the overlay signals) and the Spotify Web API. A separate GJS extension, `bro@local`, only listens to the daemon's D-Bus signals and draws the overlay.

**Tech Stack:** Rust (stable, via rustup), tokio, clap 4, serde/toml/serde_json, zbus 6, reqwest 0.13 (rustls), tiny_http 0.12, strsim 0.11, vosk 0.3 (links `libvosk.so`), whisper-rs 0.16 (whisper.cpp), the Piper binary as a subprocess, wiremock 0.6 (tests), GNOME Shell 51 ESM extension (GJS).

**Spec:** `docs/superpowers/specs/2026-12-08-bro-voice-assistant-design.md`

## Before Task 1 (the owner runs these; they need sudo or a login shell)

1. `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`, then open a new shell.
2. `sudo dnf install cmake clang` (whisper-rs builds whisper.cpp with cmake and needs libclang for bindgen). `gcc`, `g++`, `pkg-config`, `pipewire-devel` and `dbus-devel` are already installed.
3. Work on a branch, not `main`: `git switch -c feat/bro-v1` (or a worktree via superpowers:using-git-worktrees).

## Global Constraints

- Fedora 45, GNOME Shell 51.1, Wayland. No X11 tools (`xdotool`, `wmctrl`).
- All speech runs offline on CPU. Never send audio off the PC. Never write mic audio to disk.
- Never log un-woken speech. Log only accepted commands (passed gate 3) and their results.
- Nothing audible for anything that fails a gate: no chime, no "sorry".
- Paths:
  - config `~/.config/bro/config.toml`; Spotify token `~/.config/bro/spotify_token.json` (mode 0600)
  - data `~/.local/share/bro/` with `lib/libvosk.so`, `models/vosk-model-small-en-us-0.15/`, `models/ggml-base.en.bin`, `piper/piper`, `voices/en_GB-alan-medium.onnx` (+ `.onnx.json`)
  - state `~/.local/state/bro/duck.json`
  - extension `~/.local/share/gnome-shell/extensions/bro@local/`
  - unit `~/.config/systemd/user/bro.service`
  - echo-cancel `~/.config/pipewire/pipewire.conf.d/bro-echo-cancel.conf`
- D-Bus: bus name `dev.bro.Assistant`, object path `/dev/bro/Assistant`, interface `dev.bro.Assistant`.
- Audio format everywhere inside bro: 16 kHz, mono, s16le; 20 ms frames = 320 samples.
- Wake timings: 500 ms silence before "bro", 800 ms end silence, 10 000 ms max utterance, 5 000 ms wait after a lone "bro", 200 ms pre-roll.
- Wake words (gate 1 and gate 2): `bro`, `bruh`, `brow`, case-insensitive, surrounding punctuation ignored. (Vosk's small model knows `bro` and `brow` but not `bruh`; checked 2026-12-08.)
- Spotify: Authorization Code + PKCE, redirect `http://127.0.0.1:8898/callback` (port configurable), scopes exactly `user-read-playback-state user-modify-playback-state user-read-currently-playing playlist-read-private playlist-read-collaborative`. Search `limit` ≤ 10 (use 5). HTTP timeout 5 s.
- Ducking: Spotify's PipeWire stream to 30% of its current level. Spotify's sink-input has `application.name` = `Spotify`.
- Commits: local only. Never push. No `Co-Authored-By`, `Claude-Session` or any attribution trailer (owner's global rule). Message style `type(scope): summary`.
- Before using any crate API, check its current docs (Context7 or docs.rs). The versions above are the latest stable as of 2026-12-08.

## Review Focus

1. **Whisper writes commands differently than the parser expects**: "Volume fifty.", "Set volume to 80%.", "Open Obsidian." with capitals and punctuation. Expected: parsed like the plain form. Tests in Task 2.
2. **Spotify is closed**: "pause"/"next" reply "Spotify isn't running."; "play X" launches Spotify, waits up to 10 s for its device, then plays, or replies "Spotify isn't running." if no device appears. Tests in Task 8.
3. **No network, or the Spotify token is revoked**: the reply comes within the 5 s timeout ("I can't reach Spotify right now." / "Spotify isn't set up yet. Run bro setup spotify."); no hang, no crash. Tests in Task 7.
4. **The configured mic disappears** (USB headset unplugged, `bro-aec-source` missing): capture respawns `pw-record` and falls back to the default source after 3 failed starts; the daemon stays up. Test in Task 11.
5. **bro crashes or is restarted while Spotify is ducked**: the next start restores Spotify's level from `duck.json`. Test in Task 11.

---

### Task 1: Crate scaffold, CLI skeleton, config

**Files:**
- Create: `Cargo.toml`, `src/lib.rs`, `src/main.rs`, `src/config.rs`, `.gitignore`

**Interfaces:**
- Produces:
  - `config::Paths { config_dir, data_dir, state_dir, models_dir, lib_dir, piper_bin, voices_dir: PathBuf }` and `config::paths() -> Paths` (from `$HOME`; honor `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`)
  - `config::Config` (serde, every field defaulted):
    `mic_source: Option<String>` (None), `echo_cancel: bool` (true), `spotify_client_id: Option<String>` (None), `spotify_redirect_port: u16` (8898), `whisper_model: String` ("base.en"), `duck_level: f32` (0.30), `vad_threshold: f32` (0.015), `app_aliases: BTreeMap<String, String>` (empty)
  - `Config::load(path: &Path) -> anyhow::Result<Config>` (a missing file gives defaults) and `Config::default_path() -> PathBuf`
  - CLI (clap derive): `bro run [--input-wav <PATH>]`, `bro do <TEXT> [--quiet]`, `bro setup [spotify]`. Stubs print `not implemented yet` and exit 1.

- [ ] **Step 1: Write the failing tests** in `src/config.rs` `#[cfg(test)]`:

```rust
#[test]
fn defaults_when_file_missing() {
    let c = Config::load(Path::new("/nonexistent/bro.toml")).unwrap();
    assert_eq!(c.spotify_redirect_port, 8898);
    assert_eq!(c.whisper_model, "base.en");
    assert!(c.echo_cancel);
    assert!((c.duck_level - 0.30).abs() < 1e-6);
    assert!(c.mic_source.is_none());
}

#[test]
fn partial_file_keeps_other_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "echo_cancel = false\n[app_aliases]\nchrome = \"com.google.Chrome\"\n").unwrap();
    let c = Config::load(&p).unwrap();
    assert!(!c.echo_cancel);
    assert_eq!(c.app_aliases["chrome"], "com.google.Chrome");
    assert_eq!(c.spotify_redirect_port, 8898);
}
```

- [ ] **Step 2: Run** `cargo test config::` — expect FAIL (does not compile).
- [ ] **Step 3: Implement** `Cargo.toml` (edition 2024; deps: tokio full, clap derive, serde derive, serde_json, toml, anyhow, thiserror, tracing, tracing-subscriber; dev-deps: tempfile), `lib.rs` declaring `pub mod config;`, `config.rs`, and the clap skeleton in `main.rs`. `.gitignore`: `/target`.
- [ ] **Step 4: Run** `cargo test config::` — expect PASS. `cargo run -- --help` lists `run`, `do`, `setup`.
- [ ] **Step 5: Commit** `git add -A && git commit -m "feat(core): scaffold bro crate, CLI and config"`

---

### Task 2: Intent parser

**Files:**
- Create: `src/intent.rs`; modify `src/lib.rs`

**Interfaces:**
- Produces:

```rust
#[derive(Debug, Clone, PartialEq)]
pub enum VolumeChange { Up, Down, Set(u8) }

#[derive(Debug, Clone, PartialEq)]
pub enum Intent {
    OpenApp { name: String },
    Play { query: String, artist: Option<String> },
    PlayAlbum { name: String },
    PlayArtist { name: String },
    PlayPlaylist { name: String, mine: bool },
    Pause, Resume, Next, Previous,
    Volume(VolumeChange),
    Shuffle(bool),
    NowPlaying,
    Unknown,
}
pub fn parse(text: &str) -> Intent; // text has the wake word already stripped
```

Normalization before matching: lowercase; drop `%` after a number; strip punctuation except apostrophes; collapse whitespace; remove filler anywhere (`please`, `can you`, `could you`, `would you`, `for me`, `hey`) and trailing `on spotify`. Then convert number words to digits (`zero`…`nineteen`, tens `twenty`…`ninety`, `hundred`/`one hundred`, combos like `fifty five`). Volume is clamped to 0–100. Pattern order matters: playlist, album and artist forms before generic `play`.

- [ ] **Step 1: Write the failing tests** (`src/intent.rs` tests module):

```rust
fn p(s: &str) -> Intent { parse(s) }
fn s(x: &str) -> String { x.to_string() }

#[test] fn open_app() {
    assert_eq!(p("open firefox"), Intent::OpenApp { name: s("firefox") });
    assert_eq!(p("Launch Discord."), Intent::OpenApp { name: s("discord") });
    assert_eq!(p("can you start obsidian please"), Intent::OpenApp { name: s("obsidian") });
}
#[test] fn play_forms() {
    assert_eq!(p("play blinding lights"), Intent::Play { query: s("blinding lights"), artist: None });
    assert_eq!(p("Play Blinding Lights by The Weeknd."), Intent::Play { query: s("blinding lights"), artist: Some(s("the weeknd")) });
    assert_eq!(p("play the album after hours"), Intent::PlayAlbum { name: s("after hours") });
    assert_eq!(p("play album currents"), Intent::PlayAlbum { name: s("currents") });
    assert_eq!(p("play songs by tame impala"), Intent::PlayArtist { name: s("tame impala") });
    assert_eq!(p("play the artist drake"), Intent::PlayArtist { name: s("drake") });
    assert_eq!(p("play my gym playlist"), Intent::PlayPlaylist { name: s("gym"), mine: true });
    assert_eq!(p("play the playlist chill vibes"), Intent::PlayPlaylist { name: s("chill vibes"), mine: false });
    assert_eq!(p("play playlist chill vibes on spotify"), Intent::PlayPlaylist { name: s("chill vibes"), mine: false });
}
#[test] fn transport() {
    for t in ["pause", "stop", "stop the music"] { assert_eq!(p(t), Intent::Pause, "{t}"); }
    for t in ["resume", "play", "continue", "unpause", "Play."] { assert_eq!(p(t), Intent::Resume, "{t}"); }
    for t in ["next", "skip", "next song", "Skip."] { assert_eq!(p(t), Intent::Next, "{t}"); }
    for t in ["previous", "go back", "last song"] { assert_eq!(p(t), Intent::Previous, "{t}"); }
}
#[test] fn volume() {
    assert_eq!(p("volume up"), Intent::Volume(VolumeChange::Up));
    assert_eq!(p("louder"), Intent::Volume(VolumeChange::Up));
    assert_eq!(p("quieter"), Intent::Volume(VolumeChange::Down));
    assert_eq!(p("volume 50"), Intent::Volume(VolumeChange::Set(50)));
    assert_eq!(p("Volume fifty."), Intent::Volume(VolumeChange::Set(50)));
    assert_eq!(p("set volume to 80%"), Intent::Volume(VolumeChange::Set(80)));
    assert_eq!(p("volume fifty five"), Intent::Volume(VolumeChange::Set(55)));
    assert_eq!(p("volume one hundred"), Intent::Volume(VolumeChange::Set(100)));
    assert_eq!(p("volume 150"), Intent::Volume(VolumeChange::Set(100)));
}
#[test] fn shuffle_and_now_playing() {
    assert_eq!(p("shuffle on"), Intent::Shuffle(true));
    assert_eq!(p("turn shuffle off"), Intent::Shuffle(false));
    for t in ["what's playing", "What song is this?", "what is this"] { assert_eq!(p(t), Intent::NowPlaying, "{t}"); }
}
#[test] fn unknown() {
    for t in ["did you see that", "", "hold on", "open"] { assert_eq!(p(t), Intent::Unknown, "{t:?}"); }
}
```

- [ ] **Step 2: Run** `cargo test intent::` — expect FAIL.
- [ ] **Step 3: Implement** `parse` with ordered prefix rules over the normalized string. No regex crate is needed.
- [ ] **Step 4: Run** `cargo test intent::` — expect PASS.
- [ ] **Step 5: Commit** `git commit -am "feat(intent): rule-based command parser"` (add the new file first).

---

### Task 3: Wake gates, wake tracker, ring buffer, VAD

**Files:**
- Create: `src/wake.rs`, `src/audio/mod.rs`, `src/audio/ring.rs`, `src/audio/vad.rs`; modify `src/lib.rs`

**Interfaces:**
- Produces:

```rust
// wake.rs
pub fn is_wake_word(word: &str) -> bool;                // "Bro," "bro." "BRUH" "brow" -> true
pub fn strip_wake_word(transcript: &str) -> Option<String>; // gate 2: Some(rest, trimmed of leading punctuation/space) if first word is a wake word
pub struct WakeTimings { pub min_silence_before_ms: u64, pub end_silence_ms: u64, pub max_utterance_ms: u64, pub command_wait_ms: u64, pub preroll_ms: u64 }
impl Default for WakeTimings // 500, 800, 10_000, 5_000, 200
pub enum WakeEvent { Frame { t_ms: u64, speech: bool }, Words { t_ms: u64, words: Vec<String>, is_final: bool } }
#[derive(Debug, PartialEq)] pub enum WakeAction { Wake, Finish { start_ms: u64, end_ms: u64 }, Drop }
pub struct WakeTracker;
impl WakeTracker { pub fn new(t: WakeTimings) -> Self; pub fn feed(&mut self, ev: WakeEvent) -> Option<WakeAction>; pub fn reset(&mut self); pub fn is_awake(&self) -> bool }

// audio/ring.rs: absolute-time ring of 16 kHz samples
pub struct RingBuffer;
impl RingBuffer { pub fn new(capacity_ms: u64) -> Self; pub fn push(&mut self, s: &[i16]); pub fn now_ms(&self) -> u64; pub fn slice(&self, start_ms: u64, end_ms: u64) -> Vec<f32> } // f32 = i16/32768, clipped to retained window

// audio/vad.rs
pub fn rms(frame: &[i16]) -> f32;               // 0.0..=1.0
pub fn is_speech(frame: &[i16], threshold: f32) -> bool;
```

Tracker rules (frames are 20 ms; `t_ms` is the frame's end time):
- **Idle:** a speech frame after silence marks `onset = t_ms - 20`. `silence_before` is `onset` minus the end of the previous speech, or infinite if there was none. A `Words` event whose first word `is_wake_word`, during an utterance whose `silence_before ≥ 500`, returns `Wake` and goes Awake with `start = onset - preroll` (saturating). `heard_command` is `words.len() >= 2`.
- **Awake:** `Words` with ≥ 2 words sets `heard_command`. So does any non-empty `Words` after an `is_final` was seen since the wake. On a frame: if `t_ms - onset ≥ max_utterance_ms`, return `Finish{start, end: t_ms}` if `heard_command`, else `Drop`. If silence since the last speech end is ≥ `end_silence_ms`: return `Finish{start, end: last_speech_end + preroll}` if `heard_command`; otherwise go WaitCommand from `last_speech_end`.
- **WaitCommand:** a speech frame goes back to Awake. `t_ms - since ≥ command_wait_ms` returns `Drop`. The max-utterance rule still applies.
- After `Finish` or `Drop`, the tracker is Idle.

- [ ] **Step 1: Write the failing tests.** In `wake.rs`, use a helper `drive(tr, &[(from, to, speech)], words: &[(t, &[&str], final)]) -> Vec<(u64, WakeAction)>` that steps 20 ms frames and injects `Words` at their times.

```rust
#[test] fn gate2_strips_variants() {
    assert_eq!(strip_wake_word("Bro, open Firefox."), Some("open Firefox.".into()));
    assert_eq!(strip_wake_word("bruh play drake"), Some("play drake".into()));
    assert_eq!(strip_wake_word("Brother, open it"), None);
    assert_eq!(strip_wake_word("That's crazy, bro."), None);
    assert_eq!(strip_wake_word("Bro."), Some("".into()));
}
#[test] fn wake_then_finish() {
    // silence 0..1000, speech 1000..2500, silence to 4000; words at 1300 ["bro"], 1800 ["bro","open","firefox"]
    let acts = drive(/*...*/);
    assert_eq!(acts, vec![(1300, WakeAction::Wake), (3300, WakeAction::Finish { start_ms: 800, end_ms: 2700 })]);
}
#[test] fn no_wake_without_pause() {
    // speech 1000..1600 ["so"], silence 1600..1900, speech 1900..2300 words at 2000 ["bro","open"]
    assert!(drive(/*...*/).iter().all(|(_, a)| *a != WakeAction::Wake));
}
#[test] fn no_wake_mid_sentence() {
    // speech 1000..3000 continuous, words at 2800 ["that's","crazy","bro"]
    assert!(drive(/*...*/).is_empty());
}
#[test] fn lone_bro_then_command() {
    // silence 0..1000, speech 1000..1300 words 1300 ["bro"] final; silence 1300..3000; speech 3000..4000 words 3500 ["open","obsidian"]
    assert_eq!(acts, vec![(1300, WakeAction::Wake), (4800, WakeAction::Finish { start_ms: 800, end_ms: 4200 })]);
}
#[test] fn lone_bro_then_nothing() {
    // speech 1000..1300 words 1300 ["bro"] final; silence to 7000
    assert_eq!(acts, vec![(1300, WakeAction::Wake), (6300, WakeAction::Drop)]);
}
#[test] fn max_length() {
    // silence 0..1000, speech 1000..12000, words 1300 ["bro","play"]
    assert_eq!(acts.last(), Some(&(11000, WakeAction::Finish { start_ms: 800, end_ms: 11000 })));
}
```

In `ring.rs`: push 2 000 ms of samples whose value is `(i % 1000) as i16`. Then `now_ms() == 2000`, `slice(500, 600).len() == 1600`, and the first sample of `slice(500, 600)` equals `((500*16) % 1000) as f32 / 32768.0`. With capacity 1 000 ms, `slice(0, 2000).len() == 16000`.
In `vad.rs`: `rms(&[0; 320]) == 0.0`; `rms` of ±32767 alternating > 0.99; `is_speech(&[3000; 320], 0.015)` is true and `is_speech(&[100; 320], 0.015)` is false.

- [ ] **Step 2: Run** `cargo test wake:: audio::` — expect FAIL.
- [ ] **Step 3: Implement** to the rules above.
- [ ] **Step 4: Run** `cargo test wake:: audio::` — expect PASS.
- [ ] **Step 5: Commit** `feat(wake): wake gates, utterance tracker, ring buffer and VAD`

---

### Task 4: Dispatcher and reply templates

**Files:**
- Create: `src/dispatch.rs`; modify `src/lib.rs`

**Interfaces:**
- Consumes: `intent::{Intent, VolumeChange}`
- Produces:

```rust
#[derive(Debug, Clone, PartialEq)] pub struct Track { pub title: String, pub artist: String }
#[derive(Debug, thiserror::Error)] pub enum MusicError {
    #[error("not running")] NotRunning,
    #[error("not found: {0}")] NotFound(String),
    #[error("offline")] Offline,
    #[error("not logged in")] NotLoggedIn,
    #[error(transparent)] Other(#[from] anyhow::Error),
}
pub trait AppLauncher: Send + Sync {
    fn find(&self, spoken: &str) -> Option<crate::apps::AppEntry>;
    fn launch(&self, app: &crate::apps::AppEntry) -> anyhow::Result<()>;
}
pub trait Music: Send + Sync {
    async fn play(&self, intent: &Intent) -> Result<String, MusicError>; // Ok(label), e.g. "Blinding Lights by The Weeknd" or "your Gym playlist"
    async fn pause(&self) -> Result<(), MusicError>;
    async fn resume(&self) -> Result<(), MusicError>;
    async fn next(&self) -> Result<(), MusicError>;
    async fn previous(&self) -> Result<(), MusicError>;
    async fn volume(&self, change: VolumeChange) -> Result<u8, MusicError>; // new level
    async fn shuffle(&self, on: bool) -> Result<(), MusicError>;
    async fn now_playing(&self) -> Result<Option<Track>, MusicError>;
}
pub async fn dispatch<A: AppLauncher, M: Music>(intent: &Intent, apps: &A, music: &M) -> Option<String>; // None only for Intent::Unknown
```

`AppEntry` is defined in Task 5. Create a minimal `src/apps/mod.rs` now with `pub struct AppEntry { pub id: String, pub name: String, pub generic_name: Option<String>, pub keywords: Vec<String>, pub path: std::path::PathBuf }` (derive Debug, Clone, PartialEq). Task 5 adds the rest of the module.

Exact reply copy:

| Case | Reply |
|---|---|
| app launched | `Opening {entry.name}.` |
| app not found | `I couldn't find an app called {spoken}.` |
| launch error | `I couldn't open {entry.name}.` |
| play ok | `Playing {label}.` |
| play NotFound(q) | `I couldn't find {q} on Spotify.` |
| pause / resume / next / previous | `Paused.` / `Resuming.` / `Skipping.` / `Going back.` |
| volume ok | `Volume {n}.` |
| shuffle | `Shuffle on.` / `Shuffle off.` |
| now playing | `This is {title} by {artist}.` / `Nothing's playing.` |
| NotRunning | `Spotify isn't running.` |
| Offline | `I can't reach Spotify right now.` |
| NotLoggedIn | `Spotify isn't set up yet. Run bro setup spotify.` |
| Other | `Something went wrong with Spotify.` |

- [ ] **Step 1: Write the failing tests** with `FakeApps` (a map of spoken name to `AppEntry`; records launches) and `FakeMusic` (scripted results; records calls):

```rust
#[tokio::test] async fn replies() {
    let (apps, music) = fakes();
    assert_eq!(dispatch(&Intent::OpenApp { name: "firefox".into() }, &apps, &music).await.as_deref(), Some("Opening Firefox."));
    assert_eq!(dispatch(&Intent::OpenApp { name: "zzz".into() }, &apps, &music).await.as_deref(), Some("I couldn't find an app called zzz."));
    assert_eq!(dispatch(&Intent::Pause, &apps, &music).await.as_deref(), Some("Paused."));
    assert_eq!(dispatch(&Intent::Volume(VolumeChange::Set(50)), &apps, &music).await.as_deref(), Some("Volume 50."));
    assert_eq!(dispatch(&Intent::NowPlaying, &apps, &music).await.as_deref(), Some("This is Blinding Lights by The Weeknd."));
    assert_eq!(dispatch(&Intent::Unknown, &apps, &music).await, None);
}
#[tokio::test] async fn music_errors() {
    let (apps, music) = fakes_failing(MusicError::NotRunning);
    assert_eq!(dispatch(&Intent::Next, &apps, &music).await.as_deref(), Some("Spotify isn't running."));
    let (apps, music) = fakes_failing(MusicError::Offline);
    assert_eq!(dispatch(&Intent::Play { query: "x".into(), artist: None }, &apps, &music).await.as_deref(), Some("I can't reach Spotify right now."));
    let (apps, music) = fakes_failing(MusicError::NotFound("zzz".into()));
    assert_eq!(dispatch(&Intent::PlayAlbum { name: "zzz".into() }, &apps, &music).await.as_deref(), Some("I couldn't find zzz on Spotify."));
}
```

- [ ] **Step 2: Run** `cargo test dispatch::` — expect FAIL.
- [ ] **Step 3: Implement** `dispatch` as one `match` over `Intent`, with a `fn music_error_reply(&MusicError) -> String`.
- [ ] **Step 4: Run** `cargo test dispatch::` — expect PASS.
- [ ] **Step 5: Commit** `feat(dispatch): intent dispatcher and fixed reply templates`

---

### Task 5: App index, matching and launching

**Files:**
- Modify: `src/apps/mod.rs`
- Create: `tests/fixtures/apps/` (`firefox.desktop`, `hidden.desktop` with `NoDisplay=true`, `com.google.Chrome.desktop`, two `spotify*.desktop` with `Name=Spotify`, `obsidian.desktop` with `Keywords=notes;markdown;`)

**Interfaces:**
- Consumes: `dispatch::AppLauncher`, `config::Config::app_aliases`
- Produces:

```rust
pub fn parse_desktop_entry(path: &Path, contents: &str) -> Option<AppEntry>; // None if Type != Application, NoDisplay=true, Hidden=true, or no Name. Reads only [Desktop Entry]; ignores localized keys (Name[xx]).
pub fn application_dirs() -> Vec<PathBuf>; // $XDG_DATA_HOME (or ~/.local/share), then each $XDG_DATA_DIRS entry, plus /var/lib/flatpak/exports/share and /var/lib/snapd/desktop if missing; each joined with "applications"; dedupe, keep order
pub struct AppIndex { /* entries, aliases */ }
impl AppIndex {
    pub fn scan(dirs: &[PathBuf], aliases: &BTreeMap<String, String>) -> AppIndex; // first entry per lowercased Name wins (dirs order)
    pub fn find(&self, spoken: &str) -> Option<&AppEntry>;
}
pub fn launch_argv(entry: &AppEntry) -> Vec<String>; // ["systemd-run","--user","--scope","--collect","--quiet","--","gio","launch",<path>]
pub struct DesktopApps; // RwLock<AppIndex>, rescans every 5 minutes on find()
impl DesktopApps { pub fn new(aliases: BTreeMap<String, String>) -> Self }
impl AppLauncher for DesktopApps // launch spawns launch_argv and does not wait on the app
```

Matching in `find` (normalize = lowercase, keep only `[a-z0-9 ]`): 1) alias key equals spoken → entry whose `id` equals the alias value; 2) normalized `name` equals spoken; 3) best `strsim::jaro_winkler` over name, generic_name, each keyword and the id's last dot-segment, accepted if ≥ 0.85, ties to the shortest name.

- [ ] **Step 1: Write the failing tests** in `apps/mod.rs`:

```rust
#[test] fn parses_and_filters() {
    let idx = AppIndex::scan(&[fixtures()], &BTreeMap::new());
    assert!(idx.find("firefox").is_some());
    assert!(idx.find("hidden thing").is_none());
}
#[test] fn dedupes_spotify() {
    let idx = AppIndex::scan(&[fixtures()], &BTreeMap::new());
    assert_eq!(idx.entries().iter().filter(|e| e.name == "Spotify").count(), 1);
}
#[test] fn fuzzy_and_keywords_and_alias() {
    let mut al = BTreeMap::new(); al.insert("chrome".into(), "com.google.Chrome".into());
    let idx = AppIndex::scan(&[fixtures()], &al);
    assert_eq!(idx.find("chrome").unwrap().id, "com.google.Chrome");
    assert_eq!(idx.find("Obsidian").unwrap().name, "Obsidian");
    assert_eq!(idx.find("fire fox").unwrap().name, "Firefox");
    assert!(idx.find("photoshop").is_none());
}
#[test] fn launch_outside_service_cgroup() {
    let e = AppEntry { id: "firefox".into(), name: "Firefox".into(), generic_name: None, keywords: vec![], path: "/usr/share/applications/firefox.desktop".into() };
    assert_eq!(launch_argv(&e), ["systemd-run","--user","--scope","--collect","--quiet","--","gio","launch","/usr/share/applications/firefox.desktop"]);
}
```

(Add `pub fn entries(&self) -> &[AppEntry]` for the test.)

- [ ] **Step 2: Run** `cargo test apps::` — expect FAIL.
- [ ] **Step 3: Implement.** Add `strsim` to Cargo.toml.
- [ ] **Step 4: Run** `cargo test apps::` — expect PASS. Then check manually: run `systemd-run --user --scope --collect --quiet -- gio launch /var/lib/flatpak/exports/share/applications/md.obsidian.Obsidian.desktop`. Obsidian opens, and `systemctl --user status` shows it under a `run-*.scope`, not under any service.
- [ ] **Step 5: Commit** `feat(apps): desktop entry index, fuzzy matching and scoped launch`

---

### Task 6: Spotify auth (PKCE) and token store

**Files:**
- Create: `src/spotify/mod.rs`, `src/spotify/auth.rs`; modify `src/lib.rs`

**Interfaces:**
- Consumes: `dispatch::MusicError`
- Produces:

```rust
pub const SCOPES: &[&str] = &["user-read-playback-state","user-modify-playback-state","user-read-currently-playing","playlist-read-private","playlist-read-collaborative"];
pub fn new_verifier() -> String;                         // 64 chars of [A-Za-z0-9-._~]
pub fn pkce_challenge(verifier: &str) -> String;          // base64url(no pad)(sha256(verifier))
pub fn authorize_url(accounts_base: &str, client_id: &str, redirect_uri: &str, challenge: &str, state: &str) -> String;
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)] pub struct Token { pub access_token: String, pub refresh_token: String, pub expires_at: i64 }
pub struct TokenStore { pub path: PathBuf }
impl TokenStore { pub fn load(&self) -> anyhow::Result<Option<Token>>; pub fn save(&self, t: &Token) -> anyhow::Result<()> } // file mode 0600, parent dir created
pub struct Auth { /* http, accounts_base, client_id, store, cached Mutex<Option<Token>> */ }
impl Auth {
    pub fn new(http: reqwest::Client, accounts_base: String, client_id: String, store: TokenStore) -> Self;
    pub async fn access_token(&self) -> Result<String, MusicError>; // refresh if < 60 s left; no token -> NotLoggedIn; refresh 400/401 -> NotLoggedIn; network/timeout -> Offline
}
pub async fn login(accounts_base: &str, client_id: &str, port: u16, store: &TokenStore) -> anyhow::Result<()>;
// binds tiny_http on 127.0.0.1:{port}, opens the URL with `gio open`, waits for /callback, checks state, POSTs {accounts_base}/api/token (grant_type=authorization_code, code, redirect_uri, client_id, code_verifier), saves the Token, and answers the browser with "bro is connected to Spotify. You can close this tab."
```

Production `accounts_base` is `https://accounts.spotify.com`. A refresh response may omit `refresh_token`; keep the old one.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn rfc7636_vector() {
    assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU9p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
}
#[test] fn url_has_scopes_and_redirect() {
    let u = authorize_url("https://accounts.spotify.com", "cid", "http://127.0.0.1:8898/callback", "ch", "st");
    assert!(u.starts_with("https://accounts.spotify.com/authorize?"));
    assert!(u.contains("code_challenge_method=S256"));
    assert!(u.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A8898%2Fcallback"));
    assert!(u.contains("scope=user-read-playback-state%20user-modify-playback-state%20user-read-currently-playing%20playlist-read-private%20playlist-read-collaborative"));
}
#[test] fn token_file_is_private() { /* save -> metadata().permissions().mode() & 0o777 == 0o600; load roundtrips */ }
#[tokio::test] async fn refreshes_expired_token() { /* wiremock POST /api/token returns {"access_token":"new","expires_in":3600}; stored token expired -> access_token() == "new", refresh_token unchanged on disk */ }
#[tokio::test] async fn revoked_refresh_is_not_logged_in() { /* /api/token 400 {"error":"invalid_grant"} -> Err(NotLoggedIn) */ }
#[tokio::test] async fn no_token_is_not_logged_in() { /* empty store -> Err(NotLoggedIn) */ }
```

- [ ] **Step 2: Run** `cargo test spotify::auth` — expect FAIL.
- [ ] **Step 3: Implement.** Add deps: reqwest (json, form, rustls; no default OpenSSL, since `openssl-devel` is not installed), sha2, base64, rand, url, tiny_http; dev: wiremock.
- [ ] **Step 4: Run** `cargo test spotify::auth` — expect PASS.
- [ ] **Step 5: Commit** `feat(spotify): PKCE login and token store`

---

### Task 7: Spotify Web API client and play planning

**Files:**
- Create: `src/spotify/web.rs`, `src/spotify/plan.rs`

**Interfaces:**
- Consumes: `spotify::auth::Auth`, `intent::Intent`, `dispatch::MusicError`
- Produces:

```rust
// web.rs (serde types keep only the fields used)
pub enum SearchType { Track, Artist, Album, Playlist }
pub struct TrackItem { pub name: String, pub uri: String, pub artists: Vec<Named> }
pub struct Named { pub name: String }
pub struct ArtistItem { pub name: String, pub uri: String }
pub struct AlbumItem { pub name: String, pub uri: String, pub artists: Vec<Named> }
pub struct PlaylistItem { pub name: String, pub uri: String }
#[derive(Default)] pub struct SearchResults { pub tracks: Vec<TrackItem>, pub artists: Vec<ArtistItem>, pub albums: Vec<AlbumItem>, pub playlists: Vec<PlaylistItem> } // null items in Spotify arrays are skipped
pub struct Device { pub id: String, pub name: String, pub kind: String /* "type" */, pub volume_percent: Option<u8>, pub is_active: bool }
pub struct WebApi;
impl WebApi {
    pub fn new(api_base: String, auth: Auth) -> Self; // reqwest client with 5 s timeout; prod api_base "https://api.spotify.com/v1"
    pub async fn search(&self, q: &str, types: &[SearchType]) -> Result<SearchResults, MusicError>; // GET /search?q=&type=a,b&limit=5
    pub async fn my_playlists(&self) -> Result<Vec<PlaylistItem>, MusicError>; // GET /me/playlists?limit=50, follow `next`
    pub async fn devices(&self) -> Result<Vec<Device>, MusicError>; // GET /me/player/devices
    pub async fn play(&self, device_id: &str, target: &plan::PlayTarget) -> Result<(), MusicError>; // PUT /me/player/play?device_id=  body {"uris":[..]} | {"context_uri":..}
    pub async fn set_volume(&self, pct: u8) -> Result<(), MusicError>; // PUT /me/player/volume?volume_percent=
    pub async fn shuffle(&self, on: bool) -> Result<(), MusicError>;   // PUT /me/player/shuffle?state=true|false
    pub async fn current_volume(&self) -> Result<Option<u8>, MusicError>; // GET /me/player (204 -> None) .device.volume_percent
}
// Error mapping: timeout/connect -> Offline; 401 -> NotLoggedIn; 404 with reason NO_ACTIVE_DEVICE -> NotRunning; others -> Other

// plan.rs (pure)
#[derive(Debug, PartialEq)] pub enum PlayTarget { Track { uri: String }, Context { uri: String } }
#[derive(Debug, PartialEq)] pub struct PlayChoice { pub target: PlayTarget, pub label: String }
pub fn search_request(intent: &Intent) -> (String, Vec<SearchType>);
pub fn choose(intent: &Intent, results: &SearchResults, mine: &[PlaylistItem]) -> Option<PlayChoice>;
```

Rules for `search_request`:
- `Play{q, Some(a)}` → `("track:{q} artist:{a}", [Track])`
- `Play{q, None}` → `(q, [Track, Artist])`
- `PlayAlbum` → `[Album]`
- `PlayArtist` → `[Artist]`
- `PlayPlaylist` → `[Playlist]`

Rules for `choose`:
- **Play with artist:** the first track.
- **Play without artist:** the first artist if its normalized name equals the normalized query; otherwise the first track; with no tracks, the first artist.
- **Album:** the first album.
- **Artist:** the first artist.
- **Playlist:** first look in `mine` for a normalized-equal name, or `jaro_winkler ≥ 0.85`, labeled `your {name} playlist`. Otherwise the first search playlist, labeled `the {name} playlist`.
- **Track labels:** `{track} by {first artist}`.
- **Album labels:** `{album} by {first artist}`.
- **Artist labels:** `{artist}`.
- Use Spotify's casing in all labels.

- [ ] **Step 1: Write the failing tests** (`plan.rs` pure; `web.rs` with wiremock and an `Auth` whose store holds a valid token):

```rust
#[test] fn query_shapes() {
    assert_eq!(search_request(&Intent::Play { query: "blinding lights".into(), artist: Some("the weeknd".into()) }), ("track:blinding lights artist:the weeknd".into(), vec![SearchType::Track]));
    assert_eq!(search_request(&Intent::PlayPlaylist { name: "gym".into(), mine: true }).1, vec![SearchType::Playlist]);
}
#[test] fn track_label() { /* results.tracks[0] = Blinding Lights / The Weeknd -> label "Blinding Lights by The Weeknd", Track{uri} */ }
#[test] fn artist_wins_on_exact_name() { /* Play{"drake"} with artists[0].name "Drake" and some track -> Context{artist uri}, label "Drake" */ }
#[test] fn my_playlist_first() { /* mine = [Gym Bangers uri:a, Gym uri:b]; PlayPlaylist{"gym"} -> Context{b}, label "your Gym playlist" */ }
#[test] fn public_playlist_label() { /* mine empty, results.playlists[0] "Chill Vibes" -> label "the Chill Vibes playlist" */ }
#[test] fn nothing_found() { /* empty results -> None */ }
#[tokio::test] async fn play_request_shape() { /* expect PUT /me/player/play?device_id=dev1 with JSON {"context_uri":"spotify:playlist:b"} */ }
#[tokio::test] async fn search_skips_null_playlists() { /* playlists.items [null, {...}] -> 1 playlist */ }
#[tokio::test] async fn timeout_is_offline() { /* wiremock delay 6 s -> Err(Offline) within ~5 s */ }
#[tokio::test] async fn unauthorized_is_not_logged_in() { /* 401 -> Err(NotLoggedIn) */ }
```

- [ ] **Step 2: Run** `cargo test spotify::` — expect FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test spotify::` — expect PASS.
- [ ] **Step 5: Commit** `feat(spotify): web API client and play planning`

---

### Task 8: MPRIS, SpotifyMusic facade, `bro do`, `bro setup spotify`

**Files:**
- Create: `src/spotify/mpris.rs`, `src/spotify/music.rs`; modify `src/main.rs`

**Interfaces:**
- Consumes: `dispatch::{Music, MusicError, Track, AppLauncher}`, `spotify::web::WebApi`, `spotify::plan`, `apps::DesktopApps`, `spotify::auth::login`
- Produces:

```rust
pub struct Mpris;
impl Mpris {
    pub async fn new(bus_name: &str) -> anyhow::Result<Self>; // prod "org.mpris.MediaPlayer2.spotify", object "/org/mpris/MediaPlayer2"
    pub async fn is_running(&self) -> bool;                    // bus name has an owner
    pub async fn play(&self) -> Result<(), MusicError>;        // NotRunning if no owner
    pub async fn pause(&self) -> Result<(), MusicError>;
    pub async fn next(&self) -> Result<(), MusicError>;
    pub async fn previous(&self) -> Result<(), MusicError>;
    pub async fn now_playing(&self) -> Result<Option<Track>, MusicError>; // None if PlaybackStatus "Stopped" or no xesam:title; artist = xesam:artist joined ", "
}
pub struct SpotifyMusic<A: AppLauncher> { /* mpris, web: Option<WebApi>, apps: Arc<A>, device_wait: Duration (10 s), hostname: String */ }
impl<A: AppLauncher> SpotifyMusic<A> { pub fn new(mpris: Mpris, web: Option<WebApi>, apps: Arc<A>, device_wait: Duration) -> Self }
impl<A: AppLauncher> Music for SpotifyMusic<A>
```

Behavior:
- Transport and `now_playing` go through MPRIS. On a non-NotRunning MPRIS error, fall back to the Web API.
- `play`:
  1. `web` is None → NotLoggedIn.
  2. Run `search_request`, then `search`. For playlists also run `my_playlists`. Then `choose`.
  3. `choose` gave nothing and the intent is `Play{q, Some(a)}` → retry once as `Play{"{q} by {a}", None}` (for titles like "Stand by Me").
  4. Still nothing → `NotFound(original spoken target)`.
  5. Pick a device: type `Computer`, preferring `name == hostname` (from `/proc/sys/kernel/hostname`).
  6. No device → launch Spotify through `apps.find("spotify")`, then poll `devices()` every 500 ms until `device_wait`. Still none → NotRunning.
  7. `web.play(device, target)`; return the label.
- `volume`: Up/Down step 10 from `current_volume()` (default 50 when unknown), clamped to 0–100, then `set_volume`. Return the new level.

`bro do "<text>"`:
1. Strip a leading wake word if present (`strip_wake_word`, else the raw text).
2. `parse`.
3. For `Unknown`, print `(not a command)` and exit 0.
4. Otherwise `dispatch` with real `DesktopApps` and `SpotifyMusic`, and print the reply.

`bro setup spotify`: needs `spotify_client_id` in config. If it's missing, print what to do (README) and exit 1. Otherwise run `login`.

- [ ] **Step 1: Write the failing tests.**
  - MPRIS tests serve a fake `org.mpris.MediaPlayer2.Player` with zbus on the session bus under `org.mpris.MediaPlayer2.brotest{pid}`. It records calls and exposes `PlaybackStatus` and `Metadata`.
  - Facade tests use wiremock, a `FakeApps` that records launches, and `device_wait = 1 s`.

```rust
#[tokio::test] async fn pause_calls_mpris() { /* fake records "Pause" */ }
#[tokio::test] async fn now_playing_reads_metadata() { /* title "Blinding Lights", artist ["The Weeknd"] -> Track */ }
#[tokio::test] async fn not_running_when_unowned() { /* Mpris::new("org.mpris.MediaPlayer2.nobody") .pause() -> Err(NotRunning) */ }
#[tokio::test] async fn play_launches_spotify_and_waits_for_device() { /* devices: [] then [{"id":"d","name":"fedora","type":"Computer"}] -> FakeApps launched "spotify"; PUT play with device_id=d; Ok("Blinding Lights by The Weeknd") */ }
#[tokio::test] async fn play_gives_up_after_wait() { /* devices always [] -> Err(NotRunning) after ~1 s */ }
#[tokio::test] async fn stand_by_me_retries_without_artist() { /* first search (track:stand artist:me) empty, second ("stand by me") has track -> Ok("Stand by Me by Ben E. King") */ }
#[tokio::test] async fn volume_up_steps_ten() { /* GET /me/player volume 45 -> PUT volume_percent=55 -> Ok(55) */ }
```

- [ ] **Step 2: Run** `cargo test spotify::` — expect FAIL.
- [ ] **Step 3: Implement** with zbus 6 (tokio feature) and the `bro do` / `bro setup spotify` wiring.
- [ ] **Step 4: Run** `cargo test` — expect PASS. Then check manually. The owner first creates the Spotify developer app (README, Task 15), sets `spotify_client_id`, and runs `cargo run -- setup spotify`. After that:
  - `cargo run -- do "play blinding lights by the weeknd"` prints `Playing Blinding Lights by The Weeknd.` and music starts.
  - `cargo run -- do "pause"` prints `Paused.`
  - `cargo run -- do "open obsidian"` prints `Opening Obsidian.`
  - `cargo run -- do "did you see that"` prints `(not a command)`.
- [ ] **Step 5: Commit** `feat(spotify): MPRIS control, Spotify facade and bro do`

---

### Task 9: Native dependencies, Piper voice, spoken replies, test fixtures

**Files:**
- Create: `scripts/fetch-deps.sh`, `scripts/make-fixtures.sh`, `src/tts.rs`, `tests/fixtures/audio/*.wav`; modify `src/main.rs`

**Interfaces:**
- Consumes: `config::paths()`
- Produces:

```rust
pub struct Piper { pub bin: PathBuf, pub voice: PathBuf, pub sample_rate: u32 }
impl Piper {
    pub fn from_paths(p: &Paths) -> anyhow::Result<Self>; // voice en_GB-alan-medium; sample_rate from <voice>.onnx.json "audio"."sample_rate"
    pub fn synth_argv(&self) -> Vec<String>;             // [bin, "--model", voice, "--output-raw"]
    pub fn play_argv(&self) -> Vec<String>;              // ["pw-play","--rate",sr,"--channels","1","--format","s16","-"]
    pub async fn speak(&self, text: &str) -> anyhow::Result<()>; // text -> piper stdin; piper stdout -> pw-play stdin; waits for both
}
```

`scripts/fetch-deps.sh` is idempotent: it skips files that exist and downloads into `~/.local/share/bro/`:
- `lib/libvosk.so`, extracted from the `vosk-0.3.45-py3-none-linux_x86_64.whl` wheel on alphacep/vosk-api release v0.3.45. The release ships no standalone Linux x86_64 zip.
- `models/vosk-model-small-en-us-0.15/` from `https://alphacephei.com/vosk/models/vosk-model-small-en-us-0.15.zip`.
- `models/ggml-base.en.bin` and `models/ggml-small.en.bin` from `https://huggingface.co/ggerganov/whisper.cpp/resolve/main/`.
- `piper/` from rhasspy/piper release `2023.11.14-2`, asset `piper_linux_x86_64.tar.gz`. The repo is archived, but the asset is still published.
- `voices/en_GB-alan-medium.onnx` and `.onnx.json` from `https://huggingface.co/rhasspy/piper-voices/resolve/main/en/en_GB/alan/medium/`.

Verify every URL before committing.

`scripts/make-fixtures.sh` makes 16 kHz mono s16 WAVs in `tests/fixtures/audio/`, with Piper and ffmpeg (both installed). Each clip has 1 s of silence on both ends:
- `bro_open_firefox.wav`: "Bro, open Firefox."
- `bro_play_blinding_lights.wav`: "Bro, play Blinding Lights by The Weeknd."
- `thats_crazy_bro.wav`: "That's crazy, bro."
- `bro_did_you_see_that.wav`: "Bro, did you see that?"
- `bro_pause_open_obsidian.wav`: "Bro." + 1.5 s silence + "Open Obsidian."

`bro do` speaks the reply after printing it, unless `--quiet` is passed.

- [ ] **Step 1: Write the failing test:**

```rust
#[test] fn argv_shapes() {
    let p = Piper { bin: "/x/piper".into(), voice: "/v/a.onnx".into(), sample_rate: 22050 };
    assert_eq!(p.synth_argv(), ["/x/piper","--model","/v/a.onnx","--output-raw"]);
    assert_eq!(p.play_argv(), ["pw-play","--rate","22050","--channels","1","--format","s16","-"]);
}
```

- [ ] **Step 2: Run** `cargo test tts::` — expect FAIL.
- [ ] **Step 3: Implement** `tts.rs`, both scripts and the `bro do` speaking. Run `scripts/fetch-deps.sh`, then `scripts/make-fixtures.sh`.
- [ ] **Step 4: Run** `cargo test tts::` — expect PASS. Then `cargo run -- do "pause"`: you hear "Paused." in a British male voice. `ls tests/fixtures/audio/*.wav` lists 5 files.
- [ ] **Step 5: Commit** scripts, `tts.rs` and the fixture WAVs: `feat(tts): Piper voice, dependency fetch and audio fixtures`

---

### Task 10: Speech engines (Vosk stream, Whisper)

**Files:**
- Create: `build.rs`, `src/stt/mod.rs`, `src/stt/vosk.rs`, `src/stt/whisper.rs`

**Interfaces:**
- Produces:

```rust
// stt/vosk.rs
pub struct VoskWords { pub words: Vec<String>, pub is_final: bool }
pub struct VoskModel; // shared Arc
impl VoskModel { pub fn load(dir: &Path) -> anyhow::Result<Arc<Self>> }
pub struct VoskStream;
impl VoskStream {
    pub fn new(model: &Arc<VoskModel>) -> anyhow::Result<Self>; // 16 kHz, full vocabulary (no grammar)
    pub fn accept(&mut self, pcm: &[i16]) -> Option<VoskWords>; // final result when the endpointer fires, else the partial if its words changed
    pub fn reset(&mut self);
}
// stt/whisper.rs
pub struct Whisper;
impl Whisper {
    pub fn load(model: &Path, threads: i32) -> anyhow::Result<Self>; // threads 8
    pub fn transcribe(&self, pcm: &[f32], initial_prompt: &str) -> anyhow::Result<String>; // language "en", no timestamps, single segment, trimmed
}
pub fn initial_prompt(app_names: &[String]) -> String;
// "Bro, open Firefox. Bro, play Blinding Lights by The Weeknd. Bro, pause." + " Apps: " + first 30 names joined ", "
```

`build.rs` emits `cargo:rustc-link-search=native={dir}` and `cargo:rustc-link-arg=-Wl,-rpath,{dir}`. `{dir}` is `$BRO_LIB_DIR`, else `$HOME/.local/share/bro/lib`. If `libvosk.so` is missing there, the build fails with: `libvosk.so not found in {dir}; run scripts/fetch-deps.sh`.

- [ ] **Step 1: Write the failing tests.** These need the models, so mark them `#[ignore = "needs models"]` and run them with `--ignored`. A helper reads fixture WAVs with `hound` (dev-dep).

```rust
#[test] #[ignore = "needs models"] fn whisper_hears_bro_and_app() {
    let w = Whisper::load(&paths().models_dir.join("ggml-base.en.bin"), 8).unwrap();
    let t = w.transcribe(&wav("bro_open_firefox.wav"), &initial_prompt(&["Firefox".into()])).unwrap().to_lowercase();
    assert!(strip_wake_word(&t).is_some(), "{t}");
    assert!(t.contains("firefox"), "{t}");
}
#[test] #[ignore = "needs models"] fn vosk_emits_words() {
    let m = VoskModel::load(&paths().models_dir.join("vosk-model-small-en-us-0.15")).unwrap();
    let mut s = VoskStream::new(&m).unwrap();
    let mut all = vec![];
    for chunk in wav_i16("bro_play_blinding_lights.wav").chunks(320) { if let Some(w) = s.accept(chunk) { all.push(w) } }
    assert!(all.iter().any(|w| w.words.iter().any(|x| x == "play")));
}
```

- [ ] **Step 2: Run** `cargo test stt:: -- --ignored` — expect FAIL.
- [ ] **Step 3: Implement** with the `vosk` and `whisper-rs` crates (check the current API on docs.rs).
- [ ] **Step 4: Run** `cargo test stt:: -- --ignored` — expect PASS. Record how long `transcribe` takes on `bro_play_blinding_lights.wav` with `base.en` and with `small.en`, for Task 16.
- [ ] **Step 5: Commit** `feat(stt): Vosk streaming recognizer and Whisper transcription`

---

### Task 11: Audio capture supervisor and Spotify ducking

**Files:**
- Create: `src/audio/capture.rs`, `src/audio/duck.rs`, `tests/fixtures/pactl_sink_inputs.json` (from `pactl -f json list sink-inputs` with Spotify at index 130, 100%, channels `aux0`/`aux1`)

**Interfaces:**
- Produces:

```rust
// capture.rs
pub fn record_argv(source: Option<&str>) -> Vec<String>; // ["pw-record","--rate","16000","--channels","1","--format","s16"] + ["--target", src] if Some + ["-"]
pub fn spawn_capture(source: Option<String>) -> std::sync::mpsc::Receiver<Vec<i16>>;
pub fn spawn_capture_with(make_argv: impl Fn(Option<&str>) -> Vec<String> + Send + 'static, source: Option<String>) -> std::sync::mpsc::Receiver<Vec<i16>>;
// thread: spawn child, read 640-byte chunks -> Vec<i16> -> send; on exit, log a warning, wait 1 s, respawn;
// after 3 consecutive starts that yield no data with a named source, switch to None (default source) and log it
// duck.rs
#[derive(Debug, PartialEq, Serialize, Deserialize)] pub struct SinkInput { pub index: u32, pub volume_pct: u32 }
pub fn find_spotify(pactl_json: &str) -> Option<SinkInput>; // properties["application.name"] eq_ignore_ascii_case "spotify"; volume = first channel's value_percent
pub struct Ducker { level: f32, state_path: PathBuf, saved: Option<SinkInput> }
impl Ducker {
    pub fn new(level: f32, state_path: PathBuf) -> Self;
    pub fn duck(&mut self) -> anyhow::Result<()>;    // no-op if Spotify has no stream; writes state_path before lowering
    pub fn restore(&mut self) -> anyhow::Result<()>; // re-finds Spotify's current index, sets saved volume_pct, deletes state_path
    pub fn restore_after_crash(state_path: &Path) -> anyhow::Result<()>; // if the file exists: restore and delete
}
pub fn set_volume_argv(index: u32, pct: u32) -> Vec<String>; // ["pactl","set-sink-input-volume", index, "{pct}%"]
```

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn finds_spotify_stream() {
    assert_eq!(find_spotify(include_str!("../../tests/fixtures/pactl_sink_inputs.json")), Some(SinkInput { index: 130, volume_pct: 100 }));
}
#[test] fn duck_math() { assert_eq!(set_volume_argv(130, (100.0 * 0.30f32).round() as u32), ["pactl","set-sink-input-volume","130","30%"]); }
#[test] fn crash_state_roundtrip() { /* write SinkInput{130,80} to state file; restore_after_crash with a stubbed runner -> issues set 80% and removes the file */ }
#[test] fn capture_respawns() {
    let rx = spawn_capture_with(|_| vec!["sh".into(), "-c".into(), "head -c 640 /dev/zero; exit 1".into()], None);
    assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap().len(), 320);
    assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap().len(), 320); // second chunk only after a respawn
}
#[test] fn capture_falls_back_to_default() {
    // make_argv returns "exit 1" (no data) for Some(_) and "head -c 640 /dev/zero; sleep 5" for None
    let rx = spawn_capture_with(fake, Some("bro-aec-source".into()));
    assert!(rx.recv_timeout(Duration::from_secs(6)).is_ok());
}
```

Inject the command runner so `Ducker` is testable: an `fn` field defaulting to running `pactl`.

- [ ] **Step 2: Run** `cargo test audio::` — expect FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test audio::` — expect PASS. Then check manually while Spotify plays: in a scratch `main` or test with `--ignored`, `duck()` lowers the music, and `restore()` brings it back to the same level shown by `pactl list sink-inputs`.
- [ ] **Step 5: Commit** `feat(audio): pw-record capture supervisor and Spotify ducking`

---

### Task 12: Overlay D-Bus service

**Files:**
- Create: `src/overlay.rs`

**Interfaces:**
- Produces:

```rust
pub const BUS_NAME: &str = "dev.bro.Assistant";
pub const OBJECT_PATH: &str = "/dev/bro/Assistant";
pub const INTERFACE: &str = "dev.bro.Assistant";
#[derive(Debug, Clone, Copy, PartialEq)] pub enum OverlayState { Idle, Listening, Thinking, Answering }
impl OverlayState { pub fn as_str(&self) -> &'static str } // "idle" | "listening" | "thinking" | "answering"
pub trait Overlay: Send + Sync {
    fn state(&self, s: OverlayState);
    fn level(&self, l: f32);            // clamped to 0..=1
    fn transcript(&self, text: &str, is_final: bool);
    fn reply(&self, text: &str);
}
pub struct DbusOverlay; // zbus::blocking::Connection; emit errors are logged and never propagated
impl DbusOverlay { pub fn connect() -> anyhow::Result<Self> } // requests BUS_NAME with DoNotQueue; if taken -> Err("bro is already running")
pub struct NoopOverlay;
```

Signals: `StateChanged(s)`, `Level(d)`, `Transcript(s, b)`, `Reply(s)`.

- [ ] **Step 1: Write the failing tests.** Both need a session bus.

```rust
#[test] fn emits_signals() {
    // subscribe with a zbus::blocking MessageIterator (match rule interface=dev.bro.Assistant) before connect;
    // o.state(Listening); o.transcript("play", false); o.reply("Paused.")
    // -> receive StateChanged("listening"), Transcript("play", false), Reply("Paused.") in order
}
#[test] fn second_instance_refused() {
    let _a = DbusOverlay::connect().unwrap();
    assert!(DbusOverlay::connect().is_err());
}
```

Tests that own `BUS_NAME` must not run while the real service runs. Mark them `#[ignore = "owns dev.bro.Assistant"]`, run them with `--ignored --test-threads=1`, and stop `bro.service` first.

- [ ] **Step 2: Run** `cargo test overlay:: -- --ignored --test-threads=1` — expect FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the same command — expect PASS.
- [ ] **Step 5: Commit** `feat(overlay): D-Bus signal service for the overlay`

---

### Task 13: Listening pipeline and `bro run`

**Files:**
- Create: `src/pipeline.rs`, `tests/pipeline.rs`; modify `src/main.rs`

**Interfaces:**
- Consumes: everything above. `WakeTracker`, `RingBuffer`, `is_speech`, `VoskStream`, `Whisper`, `strip_wake_word`, `parse`, `Overlay`, `Ducker`, `Piper`, `dispatch`.
- Produces:

```rust
pub trait CommandHandler: Send + Sync { async fn handle(&self, intent: Intent) -> Option<String>; } // reply text
pub struct Engines { pub vosk: Arc<VoskModel>, pub whisper: Arc<Whisper>, pub prompt: String }
pub struct PipelineOptions { pub vad_threshold: f32, pub timings: WakeTimings, pub speak: bool }
pub async fn run_pipeline<H: CommandHandler>(
    frames: std::sync::mpsc::Receiver<Vec<i16>>, engines: Engines, handler: Arc<H>,
    overlay: Arc<dyn Overlay>, ducker: Option<Ducker>, tts: Option<Piper>, opts: PipelineOptions,
) -> anyhow::Result<()>; // returns when `frames` disconnects and in-flight work is done
```

Flow:
1. The **audio thread** handles each 20 ms frame:
   - `ring.push`.
   - `is_speech` → `WakeEvent::Frame`.
   - Vosk `accept` → `WakeEvent::Words`.
   - Feed both to the tracker.
   - While Awake, also send `overlay.level` every 50 ms and `overlay.transcript(words, false)`.
2. On `Wake`: `overlay.state(Listening)`, then `ducker.duck()`.
3. On `Drop`: `overlay.state(Idle)`, `ducker.restore()`, Vosk `reset`.
4. On `Finish{start,end}`, hand off to an async task:
   1. Set the `busy` flag and `overlay.state(Thinking)`.
   2. `whisper.transcribe(ring.slice(start,end))` via `spawn_blocking`.
   3. `strip_wake_word` (gate 2). On None → Idle, restore, done.
   4. `parse` (gate 3). On `Unknown` → Idle, restore, done.
   5. `overlay.transcript(final, true)`.
   6. Log `info!(command = %text, ...)`.
   7. `handler.handle(intent)` gives the reply.
   8. `overlay.reply(r)` and `overlay.state(Answering)`.
   9. `tts.speak(r)` when `speak`.
   10. `ducker.restore()`, wait 2 s, `overlay.state(Idle)`, clear `busy`.
5. While `busy`, the audio thread still pushes to the ring buffer but feeds neither the tracker nor Vosk, so bro can't hear itself. When `busy` clears: tracker `reset`, Vosk `reset`.
6. Nothing about un-woken audio is logged at info or above.

`bro run` (`main.rs`):
1. Init tracing and `Ducker::restore_after_crash`.
2. `DbusOverlay::connect()`. On Err "already running", exit 1. On another D-Bus error, use `NoopOverlay` and warn.
3. Load models and Piper.
4. The capture source:
   - `--input-wav <path>` → frames from the file, then 3 s of silence.
   - `echo_cancel` → `spawn_capture(Some("bro-aec-source"))`.
   - Otherwise → `spawn_capture(config.mic_source)`.
5. A handler wrapping `dispatch` with `DesktopApps` and `SpotifyMusic`.

- [ ] **Step 1: Write the failing tests** in `tests/pipeline.rs`, all `#[ignore = "needs models"]`. A `RecordingHandler` stores intents and returns `Some("ok")`. Run with `speak: false`, a `NoopOverlay` and no ducker.

```rust
#[tokio::test] async fn open_firefox() { assert_eq!(run_wav("bro_open_firefox.wav").await, vec![Intent::OpenApp { name: "firefox".into() }]); }
#[tokio::test] async fn mid_sentence_bro_ignored() { assert!(run_wav("thats_crazy_bro.wav").await.is_empty()); }
#[tokio::test] async fn not_a_command_ignored() { assert!(run_wav("bro_did_you_see_that.wav").await.is_empty()); }
#[tokio::test] async fn lone_bro_then_command() { assert_eq!(run_wav("bro_pause_open_obsidian.wav").await, vec![Intent::OpenApp { name: "obsidian".into() }]); }
#[tokio::test] async fn play_with_artist() { assert_eq!(run_wav("bro_play_blinding_lights.wav").await, vec![Intent::Play { query: "blinding lights".into(), artist: Some("the weeknd".into()) }]); }
```

- [ ] **Step 2: Run** `cargo test --test pipeline -- --ignored` — expect FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --test pipeline -- --ignored` — expect PASS. If Vosk misses "bro" in Piper's synthetic voice, record which clip failed and why in the task report. Do not loosen gate 1 here; Task 16 decides that with the owner's real voice. Then check live: `cargo run -- run` with `echo_cancel = false`, say "bro, open firefox", and Firefox opens and bro says "Opening Firefox."
- [ ] **Step 5: Commit** `feat(pipeline): listening pipeline with three wake gates and bro run`

---

### Task 14: GNOME Shell extension `bro@local`

**Files:**
- Create: `extension/bro@local/metadata.json`, `extension/bro@local/extension.js`, `extension/bro@local/stylesheet.css`

**Interfaces:**
- Consumes: the D-Bus contract from Task 12 (signals on `/dev/bro/Assistant`, interface `dev.bro.Assistant`)
- Produces: an extension that draws the overlay and owns no D-Bus name.

Requirements:
- `metadata.json`: `uuid` `bro@local`, `name` `bro`, `shell-version` `["51"]`.
- `extension.js` is in ESM form: `export default class BroExtension extends Extension` with `enable()`/`disable()`. `disable()` removes every actor, signal subscription and timeout it created.
- Subscribe with `Gio.DBus.session.signal_subscribe(null, 'dev.bro.Assistant', null, '/dev/bro/Assistant', null, Gio.DBusSignalFlags.NONE, cb)`. The sender is `null` so `gdbus emit` can drive it in testing.
- The panel is an `St.BoxLayout` (orb `St.Widget` + `St.Label`) added with `Main.layoutManager.addTopChrome(panel, { affectsInputRegion: false })`, `reactive: false`. Place it top-right of the primary monitor: `x = monitor.x + monitor.width - panel.width - 12`, `y = monitor.y + Main.panel.height + 8`.
- States:
  - `listening`: fade in over 150 ms; the orb scales 1.0–1.4 with `Level`; the label shows `Transcript` text, ellipsized at 28 characters.
  - `thinking`: the orb pulses on a loop.
  - `answering`: the label shows the `Reply` text and wraps to 2 lines.
  - `idle`: fade out over 300 ms, then hide.
- Look: a dark translucent rounded panel (radius 18 px, padding 10 px 14 px) and an orb with a blue-to-violet gradient. Exact colors are the builder's call.

- [ ] **Step 1: Write the check script.** Create `scripts/overlay-demo.sh`, which drives the extension without the daemon:

```bash
#!/usr/bin/env bash
set -euo pipefail
e() { gdbus emit --session --object-path /dev/bro/Assistant --signal "dev.bro.Assistant.$1" "${@:2}"; }
e StateChanged "'listening'"; for l in 0.2 0.6 0.9 0.4 0.7; do e Level "$l"; sleep 0.1; done
e Transcript "'play blinding lig'" false; sleep 0.5; e Transcript "'play blinding lights by the weeknd'" true
e StateChanged "'thinking'"; sleep 0.8
e Reply "'Playing Blinding Lights by The Weeknd.'"; e StateChanged "'answering'"; sleep 2.5
e StateChanged "'idle'"
```

- [ ] **Step 2: Install for development.** `ln -s "$PWD/extension/bro@local" ~/.local/share/gnome-shell/extensions/bro@local`. The owner logs out and back in (Wayland can't reload the shell), then runs `gnome-extensions enable bro@local`. Expected: `gnome-extensions info bro@local` shows `State: ACTIVE`.
- [ ] **Step 3: Run** `scripts/overlay-demo.sh`. Expected:
  - The panel appears top-right under the top bar, and the orb moves with level.
  - The text updates, then "Playing Blinding Lights by The Weeknd." shows.
  - The panel fades out.
  - Typing in a terminal during the demo never loses keystrokes; the panel takes no focus and clicks pass through it.
  - `journalctl --user -b -g bro@local` shows no errors.
- [ ] **Step 4: Check disable.** `gnome-extensions disable bro@local && scripts/overlay-demo.sh`: nothing appears and no errors are logged. Re-enable afterwards.
- [ ] **Step 5: Commit** `feat(overlay): bro@local GNOME Shell extension`

---

### Task 15: Setup, echo cancellation, systemd service, README

**Files:**
- Create: `src/setup.rs`, `systemd/bro.service`, `scripts/install.sh`; rewrite `README.md`; modify `src/main.rs`

**Interfaces:**
- Produces:

```rust
pub fn aec_conf(mic: Option<&str>) -> String;   // PipeWire drop-in text, below
pub fn unit_file(bin: &Path) -> String;          // systemd unit text, below
pub fn install_extension(src: &Path, dest_root: &Path) -> anyhow::Result<()>; // copies extension/bro@local (files embedded with include_str!) into dest_root/bro@local
pub fn run_setup(only_spotify: bool) -> anyhow::Result<()>;
```

`aec_conf` content (check the keys against the current PipeWire echo-cancel docs; `monitor.mode = true` uses the default sink's monitor as the echo reference without inserting a virtual sink):

```
context.modules = [
  { name = libpipewire-module-echo-cancel
    args = {
      library.name = aec/libspa-aec-webrtc
      monitor.mode = true
      capture.props = { node.name = "bro-aec-capture" node.passive = true <target.object = "{mic}" when Some> }
      source.props  = { node.name = "bro-aec-source" node.description = "bro echo-cancelled mic" priority.session = 0 }
    }
  }
]
```

`unit_file` content:

```
[Unit]
Description=bro voice assistant
PartOf=graphical-session.target
After=graphical-session.target pipewire.service pipewire-pulse.service

[Service]
ExecStart={bin} run
Restart=on-failure
RestartSec=2

[Install]
WantedBy=graphical-session.target
```

`run_setup(false)` runs these in order:
1. Write the default `config.toml` if it's missing, commented, with every key from Task 1.
2. Spotify login if `spotify_client_id` is set; otherwise print the README section name.
3. If `echo_cancel`, write `aec_conf(config.mic_source)`. Ask `Restart PipeWire now? Audio will cut out for a second. [y/N]`. On `y`, run `systemctl --user restart pipewire pipewire-pulse wireplumber`.
4. Install the extension to `~/.local/share/gnome-shell/extensions/` and try `gnome-extensions enable bro@local`. If that fails, print `Log out and back in, then run: gnome-extensions enable bro@local`.
5. Write the unit with `bin = ~/.cargo/bin/bro`, then `systemctl --user daemon-reload` and `systemctl --user enable --now bro.service`.

`scripts/install.sh` runs `scripts/fetch-deps.sh`, then `cargo install --path . --locked`, then `bro setup`.

The README covers:
1. Prerequisites (rustup, `sudo dnf install cmake clang`).
2. Creating the Spotify developer app: dashboard, Redirect URI `http://127.0.0.1:8898/callback`, Web API ticked, copy the Client ID into `~/.config/bro/config.toml` as `spotify_client_id`. Note the Premium requirement.
3. `scripts/install.sh`.
4. The commands it understands.
5. `journalctl --user -u bro -f`.
6. How to disable it.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn aec_conf_without_mic() { let c = aec_conf(None); assert!(c.contains("bro-aec-source")); assert!(c.contains("monitor.mode = true")); assert!(!c.contains("target.object")); }
#[test] fn aec_conf_with_mic() { assert!(aec_conf(Some("alsa_input.usb-Generic_AB13X")).contains("target.object = \"alsa_input.usb-Generic_AB13X\"")); }
#[test] fn unit_has_restart_and_target() { let u = unit_file(Path::new("/home/u/.cargo/bin/bro")); assert!(u.contains("ExecStart=/home/u/.cargo/bin/bro run")); assert!(u.contains("Restart=on-failure")); assert!(u.contains("WantedBy=graphical-session.target")); }
#[test] fn extension_install_copies_files() { /* tempdir -> metadata.json, extension.js, stylesheet.css exist under bro@local */ }
```

- [ ] **Step 2: Run** `cargo test setup::` — expect FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test setup::` — expect PASS. Then `scripts/install.sh` on the owner's machine. Expected:
  - `pactl list short sources` shows `bro-aec-source`.
  - `pactl get-default-source` is unchanged (`alsa_input.pci-0000_00_1f.3.analog-stereo`).
  - `systemctl --user is-active bro` prints `active`.
  - Saying "bro, pause" with Spotify playing on speakers pauses it.
- [ ] **Step 5: Commit** `feat(setup): echo cancellation, extension install, systemd service and README`

---

### Task 16: Live verification and tuning

No new features. Tune config defaults and constants, and record the results in `docs/superpowers/specs/2026-12-08-bro-voice-assistant-design.md` under a new `## Measured` section.

- [ ] **Step 1: Wake recall with the owner's voice.** With bro running (`journalctl --user -u bro -f`, plus a temporary `RUST_LOG=bro::wake=debug` that logs gate-1 decisions only while testing), the owner says 10 commands of the form "bro, …" at normal pace from their usual seat. Pass: ≥ 9 of 10 act. If gate 1 is the failure point, stop and report the numbers to the owner with options: a grammar-biased Vosk recognizer for gate 1, or Whisper `tiny.en` on each speech onset. Don't pick one silently.
- [ ] **Step 2: False wakes.** Play 10 minutes of a podcast or video through the speakers with echo cancellation on, and talk normally for 2 minutes, including sentences that start with "bro" but aren't commands. Pass: no command executes and bro makes no sound. Count overlay flashes and report them.
- [ ] **Step 3: Latency.** Time from the end of speech to the start of the reply for "bro, pause" with `base.en` and `small.en`. Keep the smaller model that meets 1.5 s; keep `small.en` only if it meets the target and `base.en` misheard names in Step 1.
- [ ] **Step 4: Idle footprint.** Measure `systemctl --user status bro` memory and `pidstat -p $(pgrep -x bro) 10 6` in a quiet room. Pass: ≤ 15% of one core and < 1.5 GB.
- [ ] **Step 5: Restart safety.** Say "bro, open obsidian", then `systemctl --user restart bro`. Obsidian stays open. Then `pkill -9 bro` while Spotify is ducked (right after saying "bro"). After the automatic restart, Spotify's stream level is back to what it was.
- [ ] **Step 6: Commit** `chore(tuning): record measured wake, latency and footprint`

---

## Self-review notes

- Spec coverage:
  - Goals 1–8 map to Tasks 15/13, 3/13, 5, 6–8, 4/9, 12/14, 11, 15.
  - Every anti-goal has a test or check: mid-sentence (3, 13), sound on non-commands (13), audio off the PC (nothing sends audio; capture is stdin only), logging (13), killed apps (5, 16), focus (14), idle load (16).
- Spec deviations, all builder-level:
  - Native libraries and models download in `scripts/fetch-deps.sh`, not `bro setup`, because `libvosk.so` must exist before `cargo build`.
  - "Resuming.", "Going back.", "Nothing's playing.", the Spotify error phrases and "the X playlist" are new reply copy the spec didn't fix.
  - Piper voice `en_GB-alan-medium`.
