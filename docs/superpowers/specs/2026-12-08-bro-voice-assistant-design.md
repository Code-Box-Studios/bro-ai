# bro: a voice assistant for the desktop

Date: 2026-12-08
Status: approved 2026-12-08

## Intent

The owner wants a Jarvis-style voice assistant on their Linux PC. It runs in the background all
the time, wakes only when they say "bro", and does what they ask. It answers out loud with short
fixed phrases. While it listens, a floating overlay appears on screen, as Siri's does. Version 1
does two things: it opens apps by name, and it controls Spotify the way Siri does. That includes
playing a named song, artist, album or playlist, the owner's own playlists included.

Later versions may add free conversation through an LLM. Version 1 deliberately does not, so
nothing the owner says leaves the PC as audio, and no part of the core loop depends on a cloud
service.

There is one user, the owner, on one machine. The owner asked for Rust.

## Goals

1. Always running: it starts at login, restarts itself if it crashes, and needs no window open.
2. Wakes on "bro" only when "bro" begins an utterance, after a pause, and is followed by a
   real command:
   - "bro, open firefox" acts. So does "bro" ... (pause) ... "open firefox".
   - "that's crazy bro" and "my bro said" never wake it.
   - "Bro, did you see that?" and a lone "Bro." are dropped silently (see Wake gates).
3. Opens installed apps by spoken name ("bro, open obsidian", "bro, launch discord").
4. Controls Spotify like Siri:
   - "bro, play [song]", "play [song] by [artist]", "play the album [X]", "play [artist]",
     "play the playlist [X]", "play my [X] playlist".
   - "bro, pause / stop / resume / play / next / skip / previous / go back".
   - "bro, volume up / volume down / volume [0-100]" (Spotify's volume, see Calls made).
   - "bro, shuffle on / shuffle off".
   - "bro, what's playing" / "what song is this".
5. Answers every accepted command out loud with a short fixed phrase, in a natural local
   voice.
6. Shows a floating Siri-style overlay while it listens, thinks and answers. The overlay never
   takes keyboard focus.
7. Lowers Spotify's volume while it listens and speaks, then restores it, as Siri does.
8. Ignores audio the PC itself plays (music, videos, calls on speakers) when listening for
   "bro".

## Non-goals for version 1

- Free conversation, questions, or any LLM.
- Closing, switching or arranging windows.
- System volume, brightness or other PC settings.
- "Play my liked songs", queue management, liking or saving tracks.
- Languages other than English.
- A settings window or tray icon. Configuration is a text file.
- Any music player other than Spotify, or more than one Spotify account.
- Owner-only voice recognition (speaker verification). Anyone in the room can command it.
- Detecting calls. Gate 3 makes it unnecessary (see Calls made).
- Desktops other than GNOME. The overlay is GNOME-specific; the daemon works without it.

## Anti-goals (failure even if it technically works)

- Waking on "bro" in the middle of normal speech, on calls, or from videos or music.
- Making any sound for something that was not an accepted command.
- Sending microphone audio off the PC, or writing audio to disk.
- Logging what the owner says unless it was an accepted command.
- Killing the apps it opened when the bro service stops or restarts.
- Stealing keyboard focus with the overlay.
- Noticeably slowing the PC while idle.

## Constraints

- Fedora 45, GNOME Shell 51.1 on Wayland. X11 tools such as `xdotool` and `wmctrl` do not
  work. GNOME does not implement the wlr layer-shell protocol, so a normal app window cannot
  pin itself on top or at a fixed position. That is why the overlay is a GNOME Shell
  extension.
- The owner already runs several GNOME Shell extensions, including local ones named
  `*@local` (`malta-clock@local`, `desktop-lyrics@local`). The bro extension follows that
  naming: `bro@local`.
- Rust is not installed yet (`cargo` and `rustc` are missing). Install it with rustup.
- Hardware: 16 CPU cores, 31 GB RAM, no NVIDIA GPU. All speech models run on CPU.
- Audio is PipeWire 1.6.12 with the PulseAudio compatibility layer. The PipeWire echo-cancel
  module (`libpipewire-module-echo-cancel.so`, WebRTC AEC) is installed. The default input is
  the built-in analog mic (`alsa_input.pci-0000_00_1f.3.analog-stereo`). A USB headset
  (`Generic AB13X`) and a webcam mic are also present. The mic must be selectable in config,
  with the system default as the default.
- Spotify is the snap package. It exposes MPRIS on the session bus as
  `org.mpris.MediaPlayer2.spotify`.
- Installed apps come from four places, all of which must be searched:
  `/usr/share/applications`, `~/.local/share/applications`,
  `/var/lib/flatpak/exports/share/applications`, and `/var/lib/snapd/desktop/applications`
  (follow `XDG_DATA_DIRS`). The same app can appear more than once; Spotify has three
  entries. Deduplicate by display name.
- Spotify Web API, as of the February 2026 Development Mode rules:
  - The developer app works only while its owner (the user) has Premium. The owner has Premium.
  - Search returns at most 10 results per request (default 5).
  - `GET /me/playlists` and the Player endpoints (play, pause, next, previous, volume, shuffle,
    devices, currently playing) remain available.
  - Playlist contents moved to `GET /playlists/{id}/items`. Version 1 should not need it,
    because playlists play by `context_uri`.
  - Sources: Spotify's February 2026 migration guide and developer blog post of 2026-02-06.

## Approaches considered

### Hearing

1. **Vosk only.** One small offline model hears everything and also transcribes commands.
   Lightest and simplest, but it mangles names ("Tame Impala" becomes "tame in palla"), so
   song and app requests would fail often. Rejected.
2. **Custom openWakeWord "bro" model + Whisper.** Training a custom wake model is fiddly. A
   model for one short syllable also fires on "bro" anywhere in a sentence, which breaks
   goal 2. Rejected.
3. **Hybrid: Vosk spots "bro", Whisper transcribes the command.** Vosk runs all the time but
   only decides whether an utterance starts with "bro". Then Whisper transcribes that
   utterance offline and accurately, names included. Cost: about one second of latency after
   the owner stops talking, and roughly 0.5 GB of models. **Chosen** (the builder's
   recommendation; the owner accepted it).

### Language

The owner asked for Rust. The speech work runs in C/C++ libraries (Vosk, whisper.cpp, Piper's
ONNX runtime) in any language, so commands will not respond noticeably faster than in Python.
Rust's real gains are a lower idle footprint, a single binary, and no dependence on the system
Python 3.15, for which audio and ML wheels may not exist yet. Cost: longer builds and C/C++
build dependencies. **Rust, as the owner chose.** Whisper runs through whisper.cpp rather than
faster-whisper; on CPU the speed is comparable.

### Overlay

1. **GNOME Shell extension** (GJS) that draws the overlay inside GNOME and takes its state
   from the daemon over D-Bus. Fixed position, always on top, smooth animation, never takes
   focus. Cost: a second small component in JavaScript. The first install needs a log out and
   back in, and a major GNOME upgrade can break it until updated. **Chosen** (the builder's
   recommendation; the owner accepted it).
2. **Borderless transparent GTK4 window from Rust.** GNOME decides where it appears, it cannot
   stay on top, and it may take focus or show a "bro is ready" notification. Rejected.
3. **X11 window under XWayland** with keep-above hints. Hacky, blurry on scaled displays, and
   focus problems remain. Rejected.

## Design

There are two components:

- **`bro`**, a Rust daemon that does all the listening, understanding and acting.
- **`bro@local`**, a GNOME Shell extension that only draws the overlay.

The daemon works with or without the extension; without it, there is voice only.

### Listening pipeline

1. Capture 16 kHz mono audio from bro's input source (normally the echo-cancelled source; see
   Echo cancellation) into a rolling buffer that holds the last few seconds.
2. Feed the audio to a Vosk English model with full vocabulary, not a grammar restricted to
   "bro". A restricted grammar would force "brother", "bra" and "broke" into "bro". Vosk's
   endpointer splits audio into utterances.
3. Run the wake gates (below). After gate 1, keep recording until about 0.8 s of silence,
   with a hard cap of about 10 s. If the owner said only "bro", keep listening up to about
   5 s for the command to start.
4. Pass the whole utterance audio, from the start of "bro", to Whisper (whisper.cpp, English
   model, CPU).
5. While bro speaks, ignore mic input so it can't hear itself.

Vosk's partial results for un-woken speech are never logged or stored.

### Wake gates

An utterance has to pass all three gates before bro makes a sound or logs anything.

1. **Gate 1 (Vosk, instant):** the utterance's first recognized word is "bro", and at least
   about 0.5 s of silence came before it. On pass, show the overlay in the listening state
   and duck Spotify. No sound plays.
2. **Gate 2 (Whisper):** the transcript starts with "bro". Allow "bro,", "Bro.", "bruh" and
   "brow".
3. **Gate 3 (parser):** the text after the wake word parses to a known intent, not
   `unknown`.

If any gate fails, the overlay fades out, Spotify's volume is restored, and nothing is spoken
or logged. "Bro, did you see that?" and a lone "Bro." followed by talk to a friend end here.

### Echo cancellation

`bro setup` installs a PipeWire drop-in config,
`~/.config/pipewire/pipewire.conf.d/bro-echo-cancel.conf`. It uses
`libpipewire-module-echo-cancel` (WebRTC) to create a virtual source, for example
`bro-aec-source`, which is the configured mic with the default output's playback subtracted.
bro listens on that source. Music, videos and the far side of calls played through speakers
then never reach the wake gates.

- Do not make the virtual source the system default. Other apps keep using the raw mic.
- Applying it requires `systemctl --user restart pipewire pipewire-pulse`. Setup asks before
  restarting, because a restart briefly interrupts audio.
- A config option lets bro use the raw mic instead, in case echo cancellation hurts
  recognition. The builder measures recognition with and without it.

### Command parser

The parser is rule-based, with no LLM. It normalizes the text (lowercase, strip punctuation
and filler such as "please", "can you", "on spotify"), then matches ordered patterns:

| Intent | Example phrasings |
|---|---|
| open_app | open / launch / start [app] |
| play_query | play [query], play [song] by [artist] |
| play_album | play the album [X], play album [X] |
| play_artist | play the artist [X], play songs by [X], play [X] (when search ranks an artist first) |
| play_playlist | play the playlist [X], play my [X] playlist, play playlist [X] |
| pause | pause, stop, stop the music |
| resume | resume, play, continue, unpause |
| next / previous | next, skip, next song / previous, go back, last song |
| volume | volume up, louder / volume down, quieter / volume [n], set volume to [n] |
| shuffle | shuffle on / off, turn shuffle on / off |
| now_playing | what's playing, what song is this, what is this |
| unknown | anything else (fails gate 3) |

The parser runs on plain text without audio, so it can be unit tested and driven from the CLI
(`bro do "play blinding lights"`).

An open_app or play command whose target can't be found still passes gate 3, because the
owner clearly gave a command. bro answers "I couldn't find [X]."

### Apps

- Index `.desktop` files from all data dirs at startup, and refresh when the dirs change (or
  every few minutes). Skip entries with `NoDisplay=true` or `Hidden=true`.
- Match the spoken name with fuzzy matching against `Name`, `GenericName`, `Keywords` and the
  file id, plus user aliases from config (for example `"chrome" = "com.google.Chrome"`).
  Below a confidence threshold, reply "I couldn't find an app called [X]."
- Launch apps so they live outside the bro service's cgroup, for example with
  `systemd-run --user --scope` around `gio launch`. That way stopping or restarting bro
  never kills them (anti-goal). The builder picks the exact mechanism and must verify it.

### Spotify

- **Transport and status** (pause, resume, next, previous, what's playing) use MPRIS over
  D-Bus. They work without internet and are instant. Fall back to the Web API only if MPRIS
  fails.
- **Play [X]** uses the Web API:
  1. Search with the type implied by the intent (track, album, artist or playlist). For
     "my [X] playlist", match against `GET /me/playlists` first, then fall back to search.
  2. Find the desktop client in `GET /me/player/devices`. If Spotify is not running, launch it
     (same launcher as apps) and wait up to about 10 s for the device to appear.
  3. `PUT /me/player/play` with `device_id`: `uris` for a track, `context_uri` for an
     album, artist or playlist.
- **Volume and shuffle** use the Web API (`/me/player/volume`, `/me/player/shuffle`). Volume
  up and down step by 10.
- **Auth:** Authorization Code with PKCE, so no client secret is stored. The owner creates a
  Spotify developer app once and puts its client ID in config. `bro setup spotify` opens the
  browser and catches the redirect on a loopback address (`http://127.0.0.1:<port>/callback`;
  the builder confirms Spotify's current redirect-URI rules). Scopes:
  `user-read-playback-state`, `user-modify-playback-state`, `user-read-currently-playing`,
  `playlist-read-private`, `playlist-read-collaborative`. Store tokens in
  `~/.config/bro/spotify_token.json` with mode 0600 and refresh them automatically.
- If Spotify is not running and the command is pause, next or similar, reply "Spotify isn't
  running."

### Ducking

At gate 1, lower Spotify's PipeWire stream to about 30% of its current level. Restore the
previous level after the reply ends or the utterance fails a gate. This changes the stream
level, not Spotify's own volume setting. On startup, restore any level left ducked by a crash.
A sentence-initial "bro" that is not a command causes a brief silent dip in the music; that
is accepted.

### Overlay

The extension draws a small floating panel in the top-right corner, under the top bar, like
Siri on macOS. It is click-through and never takes focus.

```
                                              ┌───────────────────────────────┐
  listening:                                  │  (( ● ))   play blinding lig… │
                                              └───────────────────────────────┘
                                              ┌───────────────────────────────┐
  answering:                                  │   ●   Playing Blinding Lights │
                                              │       by The Weeknd           │
                                              └───────────────────────────────┘
```

States:
- **listening:** an orb that pulses with mic level. Words appear live from Vosk partials and
  are replaced by Whisper's final transcript.
- **thinking:** the orb swirls while Whisper and the command run.
- **answering:** the reply text, shown while bro speaks. Fades out about 2 s after speech
  ends.
- **dropped:** a gate failed, so the panel fades out with no text change.

D-Bus contract: the daemon owns a session-bus name (for example `dev.bro.Assistant`) and emits
signals. The extension only listens and never calls back.
- `StateChanged(s state)`: `idle | listening | thinking | answering`.
- `Level(d level)`: mic level from 0 to 1, about 20 times a second, only while listening.
- `Transcript(s text, b final)`.
- `Reply(s text)`.

The extension targets GNOME Shell 51's ESM extension format. The exact look (colors, blur,
animation) is the builder's call within this sketch; the owner can ask for mockups.

### Voice and replies

- Use Piper TTS with an English voice, played through the default output.
- Replies are fixed templates, for example:
  - "Opening Firefox."
  - "Playing Blinding Lights by The Weeknd."
  - "Playing your Gym playlist."
  - "Paused." / "Skipping." / "Volume 50."
  - "This is Blinding Lights by The Weeknd."
  - "I couldn't find [X] on Spotify."
- Error replies stay short and spoken. Details go to the log.

### Running and setup

- A Cargo project in this repo with a `bro` binary:
  - `bro run`: the assistant in the foreground, logging to stderr.
  - `bro do "<text>"`: run one command from text, skipping audio. Used for testing.
  - `bro setup`: download models and native libraries, run the Spotify login, install the
    echo-cancel config, install and enable the extension, then install and enable the
    service.
  - `bro setup spotify`: the Spotify login alone.
- The README covers the one-time manual steps: install Rust with rustup, the system
  packages needed to build (for example `cmake`, `clang`, and the PipeWire or ALSA dev
  headers), create the Spotify developer app, and log out and back in after the extension
  is first installed.
- Config at `~/.config/bro/config.toml`: mic device, echo cancellation on or off, Spotify
  client ID, app aliases, Whisper model size, duck level.
- Models and native libraries (such as `libvosk.so`) live in `~/.local/share/bro/` and
  download during setup.
- A systemd user unit `bro.service`, tied to `graphical-session.target`, with
  `Restart=on-failure`. It needs the session's `WAYLAND_DISPLAY`, `DISPLAY` and
  `DBUS_SESSION_BUS_ADDRESS`, which GNOME imports into the user manager.
- Logs go to the journal (`journalctl --user -u bro`). Log only accepted commands and their
  results.

### Performance targets

- Idle: about 15% of one core at most, with memory under 1.5 GB including the loaded Whisper
  model. The extension adds no measurable load while idle.
- Latency: the spoken reply starts within about 1.5 s after the owner stops talking, for a
  command that needs no network. The builder picks the Whisper size (`base.en` or `small.en`)
  by measuring against this target.

## Calls made by the builder (owner may correct)

- "volume" means Spotify's volume, not system volume, because version 1 is about Spotify.
- No wake chime. The overlay is the "I'm listening" signal, so a false wake makes no sound.
- Unrecognized commands get no spoken reply and no log entry (gate 3). The trade-off: when
  bro mishears a real command, the only sign is the overlay fading out.
- No call detection. During a call, "bro, hold on" fails gate 3 and is ignored. A real
  command during a call, such as "bro, pause", still works.
- Echo cancellation is on by default. It does no harm with a headset and protects against
  speakers. The owner did not say which they use.
- Overlay in the top-right corner, under the top bar.
- Ducking lowers Spotify to about 30% while listening and speaking.
- Piper voice; systemd user service.
- The design doc is written but not committed. The owner's global rules say to commit only
  when asked.

## Left to the builder

- The crates: audio capture (`cpal` or a PipeWire binding), Vosk bindings, whisper.cpp
  bindings, how Piper runs (subprocess or ONNX bindings), the D-Bus library, the Spotify
  client (`rspotify` or plain `reqwest`), desktop-entry parsing, and fuzzy matching. Verify
  each against current docs before use.
- The Vosk model (small or large English) and whether "bro" is in its vocabulary. If it is
  missing, add it or adapt. Measure false wakes on recorded normal speech.
- The Whisper model size and any initial-prompt biasing (app names, "bro", command words)
  that improves accuracy.
- The Piper voice.
- The overlay's exact visuals within the sketch above.
- Internal module layout and test structure. At minimum, unit-test the parser, the wake-gate
  logic, the app matcher, and the Spotify intent-to-API mapping with HTTP mocked.
