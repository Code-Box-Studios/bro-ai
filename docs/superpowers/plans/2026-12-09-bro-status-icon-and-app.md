# bro Top-Bar Icon and App Window Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give bro a top-bar status icon with an on/off switch and a small GNOME app window ("bro") that shows its state and edits its main settings.

**Architecture:**
- The icon lives in the existing `bro@local` GNOME Shell extension, so it keeps working while the daemon is stopped.
- The window is a standalone GJS + libadwaita app, `dev.bro.App`, that `bro setup` installs into the app grid.
- Both start and stop `bro.service` through systemd's user D-Bus API. Both know bro is running because the bus name `dev.bro.Assistant` has an owner.
- Settings are read and written only through two new CLI commands, `bro status --json` and `bro config set`, so validation stays in Rust.

**Tech Stack:** Rust (clap, serde_json, toml_edit), GJS ESM, GTK 4, libadwaita 1, GNOME Shell 51 `PanelMenu`/`PopupMenu`, systemd user D-Bus.

**Spec:** The design is the "Design" section below. On 2026-12-09 the owner asked for "app window and a status icon" in the top bar next to the tray icons and opted out of design questions ("just do it"). The calls below were stated to them in the conversation. The product spec for bro itself is `docs/superpowers/specs/2026-12-08-bro-voice-assistant-design.md`.

## Design

**"Off" stops `bro.service`.**
- The mic is released and GNOME's orange mic indicator goes away.
- Autostart at the next login is unchanged.
- There is no separate "pause" mode.

**Top-bar icon** (extension):
- A symbolic bro icon among the tray icons.
- It is dimmed when bro is off and accent-tinted while bro is listening, thinking or answering.
- Its menu holds:
  - a switch, "bro";
  - a status line;
  - "Open bro…", which launches the app.

**App window** (`dev.bro.App`, title "bro", shown in the app grid):
- A "Listening" switch.
- Spotify: Client ID field, account state, and a "Connect" button that runs `bro setup spotify`.
- Echo cancellation switch.
- Speech model choice: base.en or small.en.
- "Spotify volume while listening", 0–100 % (`duck_level`).
- A "What you can say" list.
- Settings changes show a "Restart bro to apply your changes" banner with a Restart button.

**Not in scope:**
- Microphone choice. Changing it under echo cancellation needs a PipeWire drop-in rewrite and restart.
- Command history.
- App aliases.
- Pause mode.

## Global Constraints

- Target: Fedora 45, GNOME Shell 51.1, Wayland.
  - Typelibs `Gtk-4.0` and `Adw-1` are installed.
  - No new system packages.
  - The only new Rust dependency is `toml_edit`. Check its current version on crates.io or Context7.
- Existing names stay as they are:
  - bus name `dev.bro.Assistant`;
  - systemd user unit `bro.service`;
  - extension uuid `bro@local`.
- New names:
  - app id `dev.bro.App`, with files `dev.bro.App.desktop` and `dev.bro.App.svg`;
  - extension icon `icons/bro-symbolic.svg`.
- systemd calls go to the session bus:
  - destination `org.freedesktop.systemd1`;
  - path `/org/freedesktop/systemd1`;
  - interface `org.freedesktop.systemd1.Manager`;
  - methods `StartUnit`, `StopUnit` and `RestartUnit`;
  - argument `('bro.service', 'replace')`, reply type `(o)`.
- UI copy is plain, declarative and emoji-free. Use the exact strings this plan pins.
- The bro binary in GUI code resolves as `GLib.find_program_in_path('bro')`, falling back to `~/.cargo/bin/bro`.
- Commit on `main` with conventional `type(scope): summary` messages and no attribution trailers. Never push.
- R4 HARD RULE: implementers do not do any of the following:
  - run `bro setup`, `scripts/install.sh`, `cargo install`, `systemctl`, `gnome-extensions`, or the app (`gjs -m app/bro-app.js`);
  - write under `~/.config`, `~/.local/share` or `~/.local/state`.

  Tests use tempdirs. Visual and live checks go to the owner.
- rustfmt may be missing. If `cargo fmt` works, run it; otherwise hand-format in rustfmt style.

## Review Focus

1. **bro not installed, or the unit file missing.** Turning the switch on shows `bro isn't installed. Run scripts/install.sh.` and the switch flips back. Nothing throws. Covered in Task 2 and Task 3 (error name `org.freedesktop.systemd1.NoSuchUnit`).
2. **Hand-edited config** (comments, an `[app_aliases]` table, a typo):
   - `bro config set` changes only the one key and keeps every other line.
   - A config that fails to parse makes `bro status --json` report `config_error` and exit 0, instead of crashing the window.
   - Covered by Task 1 tests.
3. **State changed elsewhere while the window is open** (top bar, `systemctl`, a crash). The window's switch follows the bus name and never fires a start or stop when it is updated by code. Covered in Task 3 (the `_loading` guard).
4. **Extension disabled, re-enabled, or the screen locked.** The indicator, the bus watch and any in-flight D-Bus call are cleaned up, and no callback touches a destroyed actor. Covered in Task 2 (`Gio.Cancellable`).
5. **`bro` not on `PATH` in the GUI session.** The app falls back to `~/.cargo/bin/bro`. If neither exists, it shows an `Adw.StatusPage` "bro isn't installed". Covered in Task 3.

---

### Task 1: `bro status --json` and `bro config set`

**Files:**
- Create: `src/settings.rs`
- Modify: `src/lib.rs` (add `pub mod settings;`), `src/main.rs` (subcommands), `src/setup.rs` (make the default config text reachable: `pub(crate) const DEFAULT_CONFIG`), `src/config.rs` (factor a `Config::from_toml_str(&str) -> anyhow::Result<Config>` that `load` uses, including its existing `duck_level` range check), `Cargo.toml` (add `toml_edit`)
- Test: unit tests in `src/settings.rs`

**Interfaces:**
- Produces, for Tasks 2 and 3:
  - CLI `bro status --json`: prints one JSON object on stdout and exits 0, even when the config is broken. Without `--json`, it prints the same facts as `key: value` lines.
  - CLI `bro config set <key> <value>`: exits 0 on success. On failure it exits 1, prints `bro: <reason>` on stderr, and leaves the file unchanged.
  - Status JSON, exact keys:

```json
{"config_path": "/home/u/.config/bro/config.toml", "config_error": null,
 "echo_cancel": true, "whisper_model": "base.en", "duck_level": 0.3,
 "spotify_client_id": null, "spotify_connected": false, "service_installed": true}
```

```rust
pub const SETTABLE_KEYS: [&str; 4] = ["spotify_client_id", "echo_cancel", "whisper_model", "duck_level"];
pub const WHISPER_MODELS: [&str; 2] = ["base.en", "small.en"];
pub fn set_value(config_path: &Path, key: &str, value: &str) -> anyhow::Result<()>;
#[derive(Debug, serde::Serialize, PartialEq)]
pub struct Status { pub config_path: String, pub config_error: Option<String>, pub echo_cancel: bool,
    pub whisper_model: String, pub duck_level: f32, pub spotify_client_id: Option<String>,
    pub spotify_connected: bool, pub service_installed: bool }
pub fn status(config_path: &Path, token_path: &Path, unit_path: &Path) -> Status;
```

**Real paths:**
- config: `Config::default_path()`
- token: `paths().config_dir.join("spotify_token.json")`, the same path as `token_store()` in `main.rs`
- unit: `$XDG_CONFIG_HOME/systemd/user/bro.service`, the same location `run_setup` writes to

**`set_value` rules:**
- If the file is missing, start from `DEFAULT_CONFIG`.
- Edit with `toml_edit::DocumentMut` so comments and other keys survive.
- Values:
  - `echo_cancel`: only `true` or `false`.
  - `duck_level`: an f64 in 0.0..=1.0.
  - `whisper_model`: one of `WHISPER_MODELS`.
  - `spotify_client_id`: trimmed. If empty, remove the key. Otherwise it must be ASCII alphanumeric.
  - Any other key: error naming `SETTABLE_KEYS`.
- Validate the edited text with `Config::from_toml_str` before writing.
- Write atomically: a temp file in the same directory, then rename. Create the directory if it is missing.
- `status` with a config that fails to parse sets `config_error` to the error text (`{e:#}`) and uses defaults for the other fields.

- [ ] **Step 1: Write the failing tests** in `src/settings.rs`:
  - `set_creates_file_from_default_text_when_missing`:
    - Call `set_value(dir/"config.toml", "duck_level", "0.5")` on a path that doesn't exist.
    - The file contains `# bro configuration.`.
    - `Config::load` gives `duck_level == 0.5`, and every other field equals `Config::default()`.
  - `set_preserves_comments_and_other_keys`:
    - The file is `"# mine\nwhisper_model = \"small.en\"\n\n[app_aliases]\nchrome = \"com.google.Chrome\"\n"`.
    - After `set_value(.., "echo_cancel", "false")`, the text still contains `# mine`, `whisper_model = "small.en"` and `chrome = "com.google.Chrome"`.
    - `Config::load` gives `echo_cancel == false`.
  - `set_rejects_bad_values_and_leaves_file_untouched`. Each of these returns `Err`, and the file bytes stay identical:
    - `("duck_level","1.5")`
    - `("duck_level","loud")`
    - `("echo_cancel","yes")`
    - `("whisper_model","large")`
    - `("mic_volume","3")`
    - `("spotify_client_id","a b")`
  - `set_empty_client_id_removes_key`:
    - Set `"abc123"`, then set `""`.
    - `Config::load` gives `spotify_client_id == None`.
  - `status_reports_config_and_files`:
    - Config `duck_level = 0.4`, token file present, unit file absent.
    - `Status { duck_level: 0.4, spotify_connected: true, service_installed: false, config_error: None, .. }`.
  - `status_reports_parse_error_without_failing`:
    - Config `duck_levl = 0.4`.
    - `config_error` is `Some` and contains `duck_levl`; the other fields are defaults.
- [ ] **Step 2: Run** `cargo test settings::`. Expected: FAIL (does not compile; `set_value` and `status` are not defined).
- [ ] **Step 3: Implement** `src/settings.rs`, `Config::from_toml_str`, and the subcommands in `main.rs`:
  - `Command::Status { #[arg(long)] json: bool }`
  - `Command::Config { #[command(subcommand)] action: ConfigAction }` with `ConfigAction::Set { key: String, value: String }`
- [ ] **Step 4: Run** `cargo test`. Expected: all pass, no warnings.
- [ ] **Step 5: Commit** `feat(cli): bro status --json and bro config set`

---

### Task 2: Top-bar status icon in `bro@local`

**Files:**
- Create: `extension/bro@local/icons/bro-symbolic.svg` (16×16 symbolic glyph; single-color paths, no fills other than `#000` or `currentColor` style; a recognisable "b" or speech-bubble mark, builder's call)
- Modify: `extension/bro@local/extension.js`, `extension/bro@local/stylesheet.css`, `src/setup.rs` (`EXT_FILES` gains `("icons/bro-symbolic.svg", include_str!(..))`; `install_extension` creates parent directories of each file)
- Test: update `extension_install_copies_files` in `src/setup.rs` to assert `bro@local/icons/bro-symbolic.svg` exists

**Interfaces:**
- Consumes:
  - the systemd D-Bus calls from Global Constraints;
  - the existing bus watch on `dev.bro.Assistant` (extension.js `enable()`);
  - the existing `_setState` states `idle | listening | thinking | answering`.
- Produces: launches the app through `Gio.DesktopAppInfo.new('dev.bro.App.desktop')`. Task 3 installs that file.

**Requirements:**
- The indicator is a `PanelMenu.Button` (`resource:///org/gnome/shell/ui/panelMenu.js`), added with `Main.panel.addToStatusArea('bro', indicator)`.
- Its child is an `St.Icon` with:
  - `gicon` = `Gio.FileIcon` of `${this.path}/icons/bro-symbolic.svg`;
  - style class `system-status-icon`.
- Icon style classes:
  - `bro-indicator-off` (reduced opacity) while the bus name has no owner;
  - `bro-indicator-active` (accent tint matching the orb's violet) while the state is `listening`, `thinking` or `answering`.
- Menu items, from `resource:///org/gnome/shell/ui/popupMenu.js`:
  1. `PopupSwitchMenuItem('bro', running)`.
  2. A non-reactive status `PopupMenuItem` with this text:
     - `Listening for "bro"` when running;
     - `Off` when stopped;
     - `Starting…` after a start is sent and before the name appears;
     - `bro isn't installed. Run scripts/install.sh.` on a `NoSuchUnit` error;
     - otherwise the D-Bus error's message.
  3. `PopupSeparatorMenuItem`.
  4. `PopupMenuItem('Open bro…')`. It launches the desktop app, and it is hidden on menu open when `Gio.DesktopAppInfo.new('dev.bro.App.desktop')` is null.
- Switch toggled on calls `StartUnit`; toggled off calls `StopUnit`. Both are async `Gio.DBus.session.call` with a `Gio.Cancellable`. On error, `setToggleState` goes back to the real state and the status line shows the error text above.
- Running state comes only from the bus watch: name appeared means running, vanished means stopped. The existing vanished-means-idle overlay behaviour stays.
- `disable()` does all of the following:
  - cancels the cancellable;
  - destroys the indicator;
  - nulls every new field.

  Every D-Bus callback and watch callback returns early when `this._indicator` is null.
- `stylesheet.css` defines `.bro-indicator-off` and `.bro-indicator-active`.

- [ ] **Step 1: Write the failing test.** Update `extension_install_copies_files` to also assert `dest.join("bro@local/icons/bro-symbolic.svg").is_file()`.
- [ ] **Step 2: Run** `cargo test setup::`. Expected: FAIL on the icon assertion.
- [ ] **Step 3: Implement** the icon, `EXT_FILES` and `install_extension` subdirectories, the indicator in `extension.js`, and the CSS.
  - Check `PanelMenu.Button`, `addToStatusArea`, `PopupSwitchMenuItem`, `setToggleState`, `Gio.DBus.session.call` and `Gio.DBusError.get_remote_error` against the GNOME Shell 51 sources: `gresource extract` from `/usr/lib64/gnome-shell/libshell-51.so` into your scratch dir.
  - `~/.local/share/gnome-shell/extensions/*@*` and `/usr/share/gnome-shell/extensions/` are read-only references for working indicator code.
- [ ] **Step 4: Run.**
  - `cargo test`: all pass.
  - `node --check` on an ES-module copy of `extension.js`: passes.
  - Validate the SVG: `xmllint --noout` if installed, otherwise `python3 -c "import xml.dom.minidom,sys;xml.dom.minidom.parse(sys.argv[1])" extension/bro@local/icons/bro-symbolic.svg`.
- [ ] **Step 5: Commit** `feat(overlay): top-bar icon with an on/off switch`

---

### Task 3: The bro app window

**Files:**
- Create: `app/bro-app.js` (GJS ES module, `Adw.Application`) and `app/dev.bro.App.svg` (full-color scalable app icon, 128×128 viewBox, blue-to-violet like the orb)
- Modify: `src/setup.rs` (`install_app` plus a call in `run_setup` after the extension step), `README.md` (new section "Top bar and app window" after "Install": what the icon and window do, and that "Off" stops the service until the next login)
- Test: unit test in `src/setup.rs`

**Interfaces:**
- Consumes:
  - `bro status --json` and `bro config set` (Task 1, exact keys above);
  - the systemd calls (Global Constraints);
  - the bus name watch.
- Produces:

```rust
/// Writes {data_home}/bro/app/bro-app.js, {data_home}/applications/dev.bro.App.desktop
/// and {data_home}/icons/hicolor/scalable/apps/dev.bro.App.svg (files embedded with include_str!).
pub fn install_app(data_home: &Path) -> anyhow::Result<()>;
pub fn desktop_entry(app_js: &Path) -> String;
```

`desktop_entry` text (exact):

```
[Desktop Entry]
Type=Application
Name=bro
Comment=Voice assistant
Exec=gjs -m {app_js}
Icon=dev.bro.App
Categories=Utility;
StartupNotify=true
```

**Window requirements** (`Adw.Application({application_id: 'dev.bro.App'})`, single instance; a second launch presents the existing window):

- **Frame.** `Adw.ApplicationWindow`, title `bro`, default size 420×640. It contains an `Adw.ToolbarView` with an `Adw.HeaderBar`, an `Adw.Banner`, and an `Adw.PreferencesPage` holding the groups below.
- **Startup.** Resolve the binary (Global Constraints) and run `bro status --json` with `Gio.Subprocess` (async).
  - If there is no binary, show `Adw.StatusPage` with title `bro isn't installed` and description `Run scripts/install.sh from the bro folder.`
  - If `config_error` is set, show it in a red `Adw.Banner` and make the settings groups insensitive.
- **Group "bro".**
  - `Adw.SwitchRow` titled `Listening`. Its subtitle reads `Listening for "bro"` when running, `Off` when stopped, and `bro isn't installed. Run scripts/install.sh.` when `service_installed` is false; in that last case the row is insensitive.
  - It follows `Gio.bus_watch_name` on `dev.bro.Assistant`. Toggling calls `StartUnit` or `StopUnit`.
- **Group "Spotify".**
  - `Adw.EntryRow` titled `Client ID`, with `show_apply_button`. The `apply` signal runs `bro config set spotify_client_id <text>`.
  - `Adw.ActionRow` titled `Account`, with subtitle `Connected` or `Not connected`, and a suffix `Gtk.Button` labelled `Connect`.
    - The button is insensitive while there is no client id.
    - On click it runs `bro setup spotify`. While that runs, its label is `Waiting for browser…` and it is insensitive.
    - On exit it refreshes the status. On failure it shows an `Adw.Toast` with the last stderr line.
- **Group "Listening".**
  - `Adw.SwitchRow` titled `Echo cancellation`, bound to `echo_cancel`.
  - `Adw.ComboRow` titled `Speech model`, with items `base.en (faster)` and `small.en (more accurate)`, bound to `whisper_model`.
  - `Adw.SpinRow` titled `Spotify volume while listening`, range 0–100 step 5. Its subtitle shows the percent. It maps `duck_level = n / 100`.
- **Group "What you can say".** Plain `Adw.ActionRow`s with the example phrases from the README "Commands" section, verbatim. Don't invent any.
- **Writes.**
  - Each settings change runs `bro config set KEY VALUE`.
  - On success, reveal the banner `Restart bro to apply your changes` with button `Restart`. Restart calls `RestartUnit`, and the banner hides on success. If bro is off, the banner text is `Changes apply the next time bro starts`, with no button.
  - On failure, show a toast with the stderr text and re-run `status` so the control snaps back.
- **Feedback guard.** A `_loading` flag is set while controls are populated from `status` or from the bus watch. Change handlers return early while it is set.

- [ ] **Step 1: Write the failing test.** `install_app_writes_entry_icon_and_script`:
  - Use a tempdir `data_home` and call `install_app(&data_home)`.
  - These three files exist: `bro/app/bro-app.js`, `applications/dev.bro.App.desktop` and `icons/hicolor/scalable/apps/dev.bro.App.svg`.
  - The desktop file contains `Exec=gjs -m {data_home}/bro/app/bro-app.js` and `Icon=dev.bro.App`.
- [ ] **Step 2: Run** `cargo test setup::`. Expected: FAIL (`install_app` is not defined).
- [ ] **Step 3: Implement** `install_app`, `desktop_entry`, the `run_setup` call, `app/bro-app.js`, the icon and the README section.
  - Check every Adw and Gtk widget and property used against libadwaita 1 and GTK 4 docs (Context7 or the GIR files under `/usr/share/gir-1.0/` if present), including `Adw.SpinRow`, `Adw.EntryRow` `apply`, `Adw.Banner` and `Adw.ToolbarView`.
  - Note the libadwaita version in the report: `ls /usr/lib64/libadwaita-1.so*`.
- [ ] **Step 4: Run.**
  - `cargo test`: all pass, no warnings.
  - `node --check` on an ES-module copy of `app/bro-app.js`: passes.
  - Parse the SVG as XML: passes.
  - `desktop-file-validate` on a rendered entry written to your scratch dir, if installed.
- [ ] **Step 5: Commit** `feat(app): bro app window with status and settings`

---

## Deferred to the owner (live, after `scripts/install.sh` and a log-out/in)

- **Top-bar icon.**
  - The icon sits among the tray icons.
  - Switch off: bro stops and the orange mic indicator disappears.
  - Switch on: the status reads `Starting…`, then `Listening for "bro"`.
  - "Open bro…" opens the window.
- **Window.**
  - Toggling `Listening` matches the top bar.
  - Changing the speech model shows the restart banner, and Restart applies it.
  - Connect Spotify opens the browser and the account row turns `Connected`.
- **Extension disable and enable.** Run `gnome-extensions disable bro@local` and then enable it again. The icon is removed and comes back, and `journalctl --user -b -g bro@local` shows no errors.
