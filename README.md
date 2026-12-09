# bro

bro is an offline voice assistant for a Fedora GNOME desktop on Wayland. Say "bro" followed by a command and it opens an app or controls Spotify. Speech recognition and speech synthesis run on the CPU, and no audio leaves the machine. Microphone audio is never written to disk.

## Prerequisites

- Rust, installed with [rustup](https://rustup.rs).
- The build tools: `sudo dnf install cmake clang`.
- PipeWire, GNOME Shell 51 and systemd, which a default Fedora 45 install has.
- A Spotify Premium account, to control Spotify. The Spotify Web API refuses playback control on free accounts.

## Spotify developer app

bro talks to Spotify through a developer app that you create once.

1. Open the [Spotify developer dashboard](https://developer.spotify.com/dashboard) and choose Create app.
2. Set the Redirect URI to `http://127.0.0.1:8898/callback`.
3. Tick Web API as the API the app uses, then save.
4. Copy the app's Client ID into `~/.config/bro/config.toml`:

   ```toml
   spotify_client_id = "your client id"
   ```

`bro setup` writes `config.toml` the first time it runs, so you can run it once, edit the file, and run `bro setup` again. If you change `spotify_redirect_port` in the config, change the port in the Redirect URI to match.

## Install

```sh
scripts/install.sh
```

The script checks for `cargo`, `cmake` and `clang`, downloads the speech models and libraries with `scripts/fetch-deps.sh`, runs `cargo install --path . --locked`, and then runs `bro setup`. `bro setup`:

1. writes `~/.config/bro/config.toml` if it is missing,
2. signs in to Spotify in your browser, when `spotify_client_id` is set,
3. writes `~/.config/pipewire/pipewire.conf.d/bro-echo-cancel.conf` and offers to restart PipeWire,
4. installs the overlay extension to `~/.local/share/gnome-shell/extensions/bro@local` and tries to enable it,
5. installs the bro app window to `~/.local/share/applications/dev.bro.App.desktop`,
6. writes `~/.config/systemd/user/bro.service` and starts it.

Restarting PipeWire cuts audio for about a second. If the extension does not enable, log out and back in, then run `gnome-extensions enable bro@local`. `bro setup spotify` repeats only the Spotify sign-in. If the Spotify sign-in fails, `bro setup` reports the error and carries on with the other steps. Re-running `scripts/install.sh` after pulling changes rebuilds bro, installs it and restarts the service.

Echo cancellation adds a microphone named `bro-aec-source`, which bro listens on so that music from the speakers does not drown out the wake word. It does not become the default microphone. To turn it off, set `echo_cancel = false` in `~/.config/bro/config.toml`, remove `~/.config/pipewire/pipewire.conf.d/bro-echo-cancel.conf` (`bro-aec.conf` if an older bro wrote it), restart PipeWire with `systemctl --user restart pipewire pipewire-pulse wireplumber`, and restart bro with `systemctl --user restart bro`. The app window's Echo cancellation switch sets `echo_cancel` for you; it takes effect after bro restarts, and the PipeWire drop-in is still yours to remove.

## Top bar and app window

The overlay extension adds a bro icon to the top bar. Its menu has a switch that starts and stops bro, a line that reads `Listening for "bro"` or `Off`, and `Open bro…`, which opens the app window. The icon is dimmed while bro is off.

The app window, named bro in the app grid, shows the same switch as Listening and the Spotify connection. It sets the Spotify client ID, echo cancellation, the speech model and how far Spotify's volume drops while bro listens, and it lists what you can say. A change to a setting shows a banner; Restart applies it to the running bro.

Turning bro off stops the service until the next login. At login the service starts again, because `bro setup` enables it.

## Commands

Start each command with "bro". Uh, um, hey, please, can you, could you and would you before the command, and please, for me and "on Spotify" at the end, are ignored. The same words inside a title are kept, so "play hey jude" plays Hey Jude.

- `open <app>`, `launch <app>` or `start <app>` opens an installed application. A leading "the", "a" or "an" is dropped, so `open the calculator` works.
- `play <song>` or `play <song> by <artist>` plays a track.
- `play the album <name>` or `play album <name>` plays an album.
- `play songs by <artist>` or `play the artist <name>` plays an artist.
- `play my <name> playlist` plays one of your playlists, and `play the playlist <name>` plays any playlist.
- `pause`, `stop` or `stop the music` pauses.
- `resume`, `continue`, `unpause` or a bare `play` resumes.
- `next`, `skip`, `next song`, `skip track` or `skip this song` goes to the next track.
- `previous`, `go back` or `last song` goes to the previous track.
- `volume up`, `louder`, `turn it up` or `turn up the volume` raises the volume, and `quieter`, `turn it down` or `turn down the volume` lowers it.
- `volume 50`, `set the volume to 80` or `volume eighty percent` sets the volume as a percentage.
- `shuffle on` and `shuffle off` turn shuffle on and off.
- `what's playing`, `what's this` or `what song is this` reads out the current track.

## Logs

```sh
journalctl --user -u bro -f
```

The log holds the commands bro accepted and their results. Speech that is not addressed to bro is not logged.

## Disable bro

```sh
systemctl --user disable --now bro.service
gnome-extensions disable bro@local
```

The Listening switch in the app and the switch in the top-bar menu stop bro until the next login without disabling it. To remove the app window, delete `~/.local/share/bro/app/`, `~/.local/share/applications/dev.bro.App.desktop` and `~/.local/share/icons/hicolor/scalable/apps/dev.bro.App.svg`.

To remove echo cancellation as well, follow the steps at the end of the Install section.
