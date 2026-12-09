import Adw from 'gi://Adw?version=1';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gdk from 'gi://Gdk?version=4.0';
import Gtk from 'gi://Gtk?version=4.0';
import System from 'system';

Gio._promisify(Gio.Subprocess.prototype, 'communicate_utf8_async', 'communicate_utf8_finish');
Gio._promisify(Gio.DBusConnection.prototype, 'call', 'call_finish');

const APP_ID = 'dev.bro.App';
const BUS_NAME = 'dev.bro.Assistant';

const SYSTEMD_NAME = 'org.freedesktop.systemd1';
const SYSTEMD_PATH = '/org/freedesktop/systemd1';
const SYSTEMD_MANAGER = 'org.freedesktop.systemd1.Manager';
const UNIT = 'bro.service';
const NO_SUCH_UNIT = 'org.freedesktop.systemd1.NoSuchUnit';

const NOT_INSTALLED = "bro isn't installed. Run scripts/install.sh.";
const STARTING_TIMEOUT_S = 10;
const DUCK_DEBOUNCE_MS = 400;

const WHISPER_MODELS = ['base.en', 'small.en'];
const WHISPER_LABELS = ['base.en (faster)', 'small.en (more accurate)'];

// Example phrases and meanings, from the Commands section of the README.
const PHRASES = [
    ['open <app>', 'opens an installed application'],
    ['play <song> by <artist>', 'plays a track'],
    ['play the album <name>', 'plays an album'],
    ['play songs by <artist>', 'plays an artist'],
    ['play my <name> playlist', 'plays one of your playlists'],
    ['pause', 'pauses'],
    ['resume', 'resumes'],
    ['next', 'goes to the next track'],
    ['previous', 'goes to the previous track'],
    ['volume up', 'raises the volume'],
    ['volume 50', 'sets the volume as a percentage'],
    ['shuffle on', 'turns shuffle on'],
    ["what's playing", 'reads out the current track'],
];

function findBro() {
    const onPath = GLib.find_program_in_path('bro');
    if (onPath)
        return onPath;
    const fallback = GLib.build_filenamev([GLib.get_home_dir(), '.cargo', 'bin', 'bro']);
    return GLib.file_test(fallback, GLib.FileTest.IS_EXECUTABLE) ? fallback : null;
}

function lastLine(text) {
    const lines = (text ?? '').split('\n').map(l => l.trim()).filter(l => l);
    return lines.length ? lines[lines.length - 1] : '';
}

class BroWindow {
    constructor(app, bro, onClosed, shared) {
        this._shared = shared;
        this._app = app;
        this._onClosed = onClosed;
        this._duckValue = 30;
        this._bro = bro;
        this._loading = false;
        this._destroyed = false;
        this._running = false;
        this._starting = false;
        this._stopping = false;
        this._installed = true;
        this._clientId = '';
        this._changed = false;
        this._configError = null;
        this._duckTimeoutId = 0;
        this._startingTimeoutId = 0;
        this._watchId = 0;
        this._writeChain = Promise.resolve();
        this._writesInFlight = 0;
        this._cancellable = new Gio.Cancellable();

        this._connectDone = result => this._onConnectDone(result);
        this._shared.onConnectDone = this._connectDone;
        this._build();
        this._window.connect('destroy', () => this._onDestroy());
        if (!bro)
            return;
        this._watchId = Gio.bus_watch_name(Gio.BusType.SESSION, BUS_NAME,
            Gio.BusNameWatcherFlags.NONE,
            () => this._setRunning(true),
            () => this._setRunning(false));
        this._refresh();
    }

    present() {
        this._window.present();
    }

    _onDestroy() {
        this._destroyed = true;
        if (this._shared.onConnectDone === this._connectDone)
            this._shared.onConnectDone = null;
        this._cancellable.cancel();
        if (this._watchId) {
            Gio.bus_unwatch_name(this._watchId);
            this._watchId = 0;
        }
        if (this._startingTimeoutId) {
            GLib.source_remove(this._startingTimeoutId);
            this._startingTimeoutId = 0;
        }
        // A spin the user made just before closing is still written.
        if (this._duckTimeoutId) {
            GLib.source_remove(this._duckTimeoutId);
            this._duckTimeoutId = 0;
            this._writeDuck();
        }
        this._onClosed();
    }

    _build() {
        this._window = new Adw.ApplicationWindow({
            application: this._app,
            title: 'bro',
            default_width: 420,
            default_height: 640,
        });

        this._toasts = new Adw.ToastOverlay();
        const toolbar = new Adw.ToolbarView();
        toolbar.add_top_bar(new Adw.HeaderBar());

        this._errorBanner = new Adw.Banner({use_markup: false, revealed: false});
        this._errorBanner.add_css_class('error');
        this._restartBanner = new Adw.Banner({use_markup: false, revealed: false});
        toolbar.add_top_bar(this._errorBanner);
        toolbar.add_top_bar(this._restartBanner);
        this._restartBanner.connect('button-clicked', () => this._restart());

        this._stack = new Gtk.Stack();
        toolbar.set_content(this._stack);
        this._toasts.set_child(toolbar);
        this._window.set_content(this._toasts);

        this._stack.add_named(new Adw.StatusPage({
            icon_name: 'dialog-warning-symbolic',
            title: "bro isn't installed",
            description: 'Run scripts/install.sh from the bro folder.',
        }), 'missing');

        const page = new Adw.PreferencesPage();
        this._stack.add_named(page, 'settings');

        // bro
        const broGroup = new Adw.PreferencesGroup({title: 'bro'});
        this._listenRow = new Adw.SwitchRow({title: 'Listening', use_markup: false});
        this._listenRow.connect('notify::active', () => this._onListenToggled());
        broGroup.add(this._listenRow);
        page.add(broGroup);

        // Spotify
        this._spotifyGroup = new Adw.PreferencesGroup({title: 'Spotify'});
        this._clientRow = new Adw.EntryRow({title: 'Client ID', show_apply_button: true});
        this._clientRow.connect('apply', () => this._onClientIdApplied());
        this._accountRow = new Adw.ActionRow({title: 'Account', use_markup: false});
        this._connectButton = new Gtk.Button({label: 'Connect', valign: Gtk.Align.CENTER});
        this._connectButton.connect('clicked', () => this._connectSpotify());
        this._accountRow.add_suffix(this._connectButton);
        this._spotifyGroup.add(this._clientRow);
        this._spotifyGroup.add(this._accountRow);
        page.add(this._spotifyGroup);

        // Listening
        this._listeningGroup = new Adw.PreferencesGroup({title: 'Listening'});
        this._echoRow = new Adw.SwitchRow({title: 'Echo cancellation', use_markup: false});
        this._echoRow.connect('notify::active', () => {
            if (!this._loading)
                this._set('echo_cancel', this._echoRow.active ? 'true' : 'false');
        });
        this._modelRow = new Adw.ComboRow({
            title: 'Speech model',
            use_markup: false,
            model: Gtk.StringList.new(WHISPER_LABELS),
        });
        this._modelRow.connect('notify::selected', () => {
            if (!this._loading)
                this._set('whisper_model', WHISPER_MODELS[this._modelRow.selected]);
        });
        this._duckRow = new Adw.SpinRow({
            title: 'Spotify volume while listening',
            use_markup: false,
            adjustment: new Gtk.Adjustment({
                lower: 0, upper: 100, step_increment: 5, page_increment: 10, value: 30,
            }),
            digits: 0,
            snap_to_ticks: true,
        });
        this._duckRow.connect('notify::value', () => this._onDuckChanged());
        this._listeningGroup.add(this._echoRow);
        this._listeningGroup.add(this._modelRow);
        this._listeningGroup.add(this._duckRow);
        page.add(this._listeningGroup);

        // What you can say
        const sayGroup = new Adw.PreferencesGroup({
            title: 'What you can say',
            description: 'Start each command with "bro".',
        });
        for (const [phrase, meaning] of PHRASES) {
            sayGroup.add(new Adw.ActionRow({
                title: phrase, subtitle: meaning, use_markup: false,
            }));
        }
        page.add(sayGroup);

        this._updateDuckSubtitle();
        this._updateListenRow();
        this._stack.set_visible_child_name(this._bro ? 'settings' : 'missing');
    }

    // ---- helpers ----

    _toast(text) {
        if (this._destroyed)
            return;
        this._toasts.add_toast(new Adw.Toast({title: text, use_markup: false}));
    }

    // Runs bro with `args`; resolves {ok, stdout, stderr} and never rejects.
    // The app is held for the run so a closed window does not cut it short.
    async _run(args, {closeStdin = false} = {}) {
        this._app.hold();
        try {
            const flags = Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE |
                (closeStdin ? Gio.SubprocessFlags.STDIN_PIPE : 0);
            const proc = new Gio.Subprocess({argv: [this._bro, ...args], flags});
            proc.init(null);
            const [stdout, stderr] = await proc.communicate_utf8_async(null, null);
            return {ok: proc.get_successful(), stdout: stdout ?? '', stderr: stderr ?? ''};
        } catch (e) {
            return {ok: false, stdout: '', stderr: e.message};
        } finally {
            this._app.release();
        }
    }

    // ---- status ----

    async _refresh() {
        const result = await this._run(['status', '--json']);
        if (this._destroyed)
            return;
        let status = null;
        if (result.ok) {
            try {
                status = JSON.parse(result.stdout);
            } catch (e) {
                result.stderr = `Could not read bro status: ${e.message}`;
            }
        }
        if (!status) {
            this._setConfigError(lastLine(result.stderr) || 'Could not read bro status.');
            return;
        }
        this._populate(status);
    }

    _populate(status) {
        this._loading = true;
        try {
            this._installed = status.service_installed;
            this._clientId = status.spotify_client_id ?? '';
            this._clientRow.text = this._clientId;
            this._accountRow.subtitle = status.spotify_connected ? 'Connected' : 'Not connected';
            this._echoRow.active = status.echo_cancel;
            const index = WHISPER_MODELS.indexOf(status.whisper_model);
            this._modelRow.selected = index >= 0 ? index : 0;
            this._duckRow.value = Math.round(status.duck_level * 100);
            this._updateDuckSubtitle();
            this._updateListenRow();
            this._updateConnectButton();
        } finally {
            this._loading = false;
        }
        this._setConfigError(status.config_error ? `Config error: ${lastLine(status.config_error)}` : null);
    }

    _setConfigError(message) {
        this._configError = message ?? null;
        this._errorBanner.title = message ?? '';
        this._errorBanner.revealed = !!message;
        this._spotifyGroup.sensitive = !message;
        this._listeningGroup.sensitive = !message;
    }

    // ---- bro group ----

    _setRunning(running) {
        if (this._destroyed)
            return;
        const started = running && !this._running;
        this._running = running;
        // A bro that starts after the edit has read the new config, unless a
        // write is still in flight.
        if (started && this._writesInFlight === 0)
            this._changed = false;
        if (running)
            this._setStarting(false);
        else
            this._setStopping(false);
        this._updateListenRow();
        this._updateRestartBanner();
    }

    _setStarting(starting) {
        this._starting = starting;
        if (starting)
            this._stopping = false;
        this._armPendingTimeout();
    }

    _setStopping(stopping) {
        this._stopping = stopping;
        if (stopping)
            this._starting = false;
        this._armPendingTimeout();
    }

    // One timer covers "Starting…" and "Stopping…": a unit that starts and
    // exits at once never owns the bus name, and a stop may never be seen.
    _armPendingTimeout() {
        if (this._startingTimeoutId) {
            GLib.source_remove(this._startingTimeoutId);
            this._startingTimeoutId = 0;
        }
        if (!this._starting && !this._stopping)
            return;
        this._startingTimeoutId = GLib.timeout_add_seconds(
            GLib.PRIORITY_DEFAULT, STARTING_TIMEOUT_S, () => {
                this._startingTimeoutId = 0;
                this._starting = false;
                this._stopping = false;
                this._updateListenRow();
                return GLib.SOURCE_REMOVE;
            });
    }

    _updateListenRow() {
        this._loading = true;
        try {
            if (!this._installed) {
                this._listenRow.active = false;
                this._listenRow.subtitle = NOT_INSTALLED;
                this._listenRow.sensitive = false;
            } else {
                this._listenRow.sensitive = true;
                this._listenRow.active = this._effectiveOn();
                if (this._stopping)
                    this._listenRow.subtitle = 'Stopping…';
                else if (this._running)
                    this._listenRow.subtitle = 'Listening for "bro"';
                else if (this._starting)
                    this._listenRow.subtitle = 'Starting…';
                else
                    this._listenRow.subtitle = 'Off';
            }
        } finally {
            this._loading = false;
        }
    }

    // What the switch shows: a stop in flight reads as off while the name
    // is still on the bus.
    _effectiveOn() {
        return this._stopping ? false : this._running || this._starting;
    }

    async _callSystemd(method) {
        const reply = await Gio.DBus.session.call(
            SYSTEMD_NAME, SYSTEMD_PATH, SYSTEMD_MANAGER, method,
            new GLib.Variant('(ss)', [UNIT, 'replace']),
            GLib.VariantType.new('(o)'),
            Gio.DBusCallFlags.NONE, -1, this._cancellable);
        return reply;
    }

    _systemdError(e) {
        if (!(e instanceof GLib.Error))
            return String(e);
        if (Gio.DBusError.get_remote_error(e) === NO_SUCH_UNIT)
            return NOT_INSTALLED;
        Gio.DBusError.strip_remote_error(e);
        return e.message;
    }

    async _onListenToggled() {
        // Only a user flip may call systemd; code updates set _loading.
        if (this._loading || this._destroyed)
            return;
        const on = this._listenRow.active;
        if (on === this._effectiveOn())
            return;
        if (on)
            this._setStarting(true);
        else
            this._setStopping(true);
        this._updateListenRow();
        try {
            await this._callSystemd(on ? 'StartUnit' : 'StopUnit');
        } catch (e) {
            if (this._destroyed ||
                (e instanceof GLib.Error &&
                 e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED)))
                return;
            const message = this._systemdError(e);
            if (message === NOT_INSTALLED)
                this._installed = false;
            // Restore the real state.
            this._setStarting(false);
            this._setStopping(false);
            this._updateListenRow();
            this._toast(message);
        }
    }

    // ---- restart banner ----

    _updateRestartBanner() {
        if (!this._changed) {
            this._restartBanner.revealed = false;
            return;
        }
        if (this._running) {
            this._restartBanner.title = 'Restart bro to apply your changes';
            this._restartBanner.button_label = 'Restart';
        } else {
            this._restartBanner.title = 'Changes apply the next time bro starts';
            this._restartBanner.button_label = '';
        }
        this._restartBanner.revealed = true;
    }

    async _restart() {
        try {
            await this._callSystemd('RestartUnit');
        } catch (e) {
            if (this._destroyed ||
                (e instanceof GLib.Error &&
                 e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED)))
                return;
            this._toast(this._systemdError(e));
            return;
        }
        if (this._destroyed)
            return;
        this._changed = false;
        this._updateRestartBanner();
    }

    // ---- settings writes ----

    // Writes run one at a time so two config edits never race on the file.
    _set(key, value) {
        this._writesInFlight++;
        const job = this._writeChain.then(() => this._write(key, value))
            .finally(() => this._writesInFlight--);
        this._writeChain = job.catch(() => {});
        return job;
    }

    async _write(key, value) {
        const result = await this._run(['config', 'set', key, value]);
        if (this._destroyed)
            return false;
        if (result.ok) {
            this._changed = true;
            this._updateRestartBanner();
            return true;
        }
        this._toast(lastLine(result.stderr) || `Could not set ${key}.`);
        this._refresh();
        return false;
    }

    async _onClientIdApplied() {
        if (this._loading)
            return;
        const text = this._clientRow.text.trim();
        if (await this._set('spotify_client_id', text)) {
            this._clientId = text;
            this._updateConnectButton();
        }
    }

    _updateDuckSubtitle() {
        this._duckValue = Math.round(this._duckRow.value);
        this._duckRow.subtitle = `${this._duckValue}%`;
    }

    _onDuckChanged() {
        this._updateDuckSubtitle();
        if (this._loading)
            return;
        if (this._duckTimeoutId)
            GLib.source_remove(this._duckTimeoutId);
        this._duckTimeoutId = GLib.timeout_add(
            GLib.PRIORITY_DEFAULT, DUCK_DEBOUNCE_MS, () => {
                this._duckTimeoutId = 0;
                this._writeDuck();
                return GLib.SOURCE_REMOVE;
            });
    }

    _writeDuck() {
        this._set('duck_level', (this._duckValue / 100).toFixed(2));
    }

    // ---- Spotify ----

    _updateConnectButton() {
        if (this._shared.connecting) {
            this._connectButton.label = 'Waiting for browser…';
            this._connectButton.sensitive = false;
        } else {
            this._connectButton.label = 'Connect';
            this._connectButton.sensitive = this._clientId !== '';
        }
    }

    async _connectSpotify() {
        if (this._shared.connecting)
            return;
        this._shared.connecting = true;
        this._updateConnectButton();
        // The sign-in can take minutes. It runs under an app hold, so it
        // finishes even if this window is closed.
        const result = await this._run(['setup', 'spotify'], {closeStdin: true});
        this._shared.connecting = false;
        // Whichever window is open now reports the result, not necessarily
        // the one that started the login.
        this._shared.onConnectDone?.(result);
    }

    _onConnectDone(result) {
        if (this._destroyed)
            return;
        this._updateConnectButton();
        if (!result.ok)
            this._toast(lastLine(result.stderr) || 'Spotify sign-in failed.');
        this._refresh();
    }
}

class BroApp {
    constructor() {
        this._bro = findBro();
        // Spotify sign-in state outlives any one window, so a reopened
        // window cannot start a second login.
        this._shared = {connecting: false};
        this._app = new Adw.Application({application_id: APP_ID});
        this._app.connect('startup', () => {
            // Adw.Banner colours itself from --banner-color, not .error.
            const css = new Gtk.CssProvider();
            css.load_from_string('banner.error { --banner-color: var(--error-bg-color); }');
            Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css,
                Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
        });
        this._app.connect('activate', () => {
            if (!this._win)
                this._win = new BroWindow(this._app, this._bro, () => {
                    this._win = null;
                }, this._shared);
            this._win.present();
        });
    }

    run(argv) {
        return this._app.run(argv);
    }
}

new BroApp().run([System.programInvocationName, ...System.programArgs]);
