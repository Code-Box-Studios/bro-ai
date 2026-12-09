import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Graphene from 'gi://Graphene';
import Pango from 'gi://Pango';
import St from 'gi://St';

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';

const BUS_NAME = 'dev.bro.Assistant';
const OBJECT_PATH = '/dev/bro/Assistant';
const INTERFACE = 'dev.bro.Assistant';

const SYSTEMD_NAME = 'org.freedesktop.systemd1';
const SYSTEMD_PATH = '/org/freedesktop/systemd1';
const SYSTEMD_MANAGER = 'org.freedesktop.systemd1.Manager';
const UNIT = 'bro.service';
const NO_SUCH_UNIT = 'org.freedesktop.systemd1.NoSuchUnit';
const APP_DESKTOP_ID = 'dev.bro.App.desktop';
const STARTING_TIMEOUT_S = 10;
const OFF_OPACITY = 110;

const MARGIN = 12;
const FADE_IN_MS = 150;
const FADE_OUT_MS = 300;
const LEVEL_EASE_MS = 50;
const PULSE_MS = 600;
const PULSE_SCALE = 1.3;
const MAX_SCALE = 1.4;
const TRANSCRIPT_MAX_CHARS = 28;
const LABEL_MAX_WIDTH = 320;
const REPLY_MAX_HEIGHT = 36; // two lines at 13px

export default class BroExtension extends Extension {
    enable() {
        this._state = 'idle';
        this._fadeToken = 0;
        this._running = false;
        this._starting = false;
        this._stopping = false;
        this._error = null;
        this._syncing = false;

        this._orb = new St.Widget({
            style_class: 'bro-orb',
            y_align: Clutter.ActorAlign.CENTER,
            pivot_point: new Graphene.Point({x: 0.5, y: 0.5}),
        });
        this._label = new St.Label({
            style_class: 'bro-label',
            y_align: Clutter.ActorAlign.CENTER,
            style: `max-width: ${LABEL_MAX_WIDTH}px;`,
        });
        this._label.clutter_text.set({
            ellipsize: Pango.EllipsizeMode.END,
            line_wrap: false,
        });

        this._panel = new St.BoxLayout({
            style_class: 'bro-panel',
            orientation: Clutter.Orientation.HORIZONTAL,
            reactive: false,
            can_focus: false,
            visible: false,
            opacity: 0,
        });
        this._panel.add_child(this._orb);
        this._panel.add_child(this._label);
        Main.layoutManager.addTopChrome(this._panel, {affectsInputRegion: false});

        this._widthId = this._panel.connect('notify::width', () => this._reposition());
        this._monitorsId = Main.layoutManager.connect(
            'monitors-changed', () => this._reposition());

        this._subscriptionId = Gio.DBus.session.signal_subscribe(
            null, INTERFACE, null, OBJECT_PATH, null,
            Gio.DBusSignalFlags.NONE, this._onSignal.bind(this));
        this._buildIndicator();

        // A bro that crashed or was killed never says 'idle'; its bus name
        // vanishing is the last word.
        this._watchId = Gio.bus_watch_name(Gio.BusType.SESSION,
            BUS_NAME, Gio.BusNameWatcherFlags.NONE,
            () => this._setRunning(true),
            () => {
                this._setState('idle');
                this._setRunning(false);
            });
    }

    disable() {
        if (this._cancellable) {
            this._cancellable.cancel();
            this._cancellable = null;
        }
        if (this._startingTimeoutId) {
            GLib.source_remove(this._startingTimeoutId);
            this._startingTimeoutId = null;
        }
        if (this._indicator) {
            if (this._menuOpenId) {
                this._indicator.menu.disconnect(this._menuOpenId);
                this._menuOpenId = null;
            }
            if (this._toggledId) {
                this._switchItem.disconnect(this._toggledId);
                this._toggledId = null;
            }
            if (this._openActivateId) {
                this._openItem.disconnect(this._openActivateId);
                this._openActivateId = null;
            }
            this._indicator.destroy();
        }
        this._indicator = null;
        this._icon = null;
        this._switchItem = null;
        this._statusItem = null;
        this._openItem = null;
        this._openSeparator = null;
        this._running = null;
        this._starting = null;
        this._stopping = null;
        this._error = null;
        this._syncing = null;

        if (this._watchId) {
            Gio.bus_unwatch_name(this._watchId);
            this._watchId = null;
        }
        if (this._subscriptionId) {
            Gio.DBus.session.signal_unsubscribe(this._subscriptionId);
            this._subscriptionId = null;
        }
        if (this._monitorsId) {
            Main.layoutManager.disconnect(this._monitorsId);
            this._monitorsId = null;
        }
        if (this._panel) {
            if (this._widthId) {
                this._panel.disconnect(this._widthId);
                this._widthId = null;
            }
            this._panel.remove_all_transitions();
            this._orb?.remove_all_transitions();
            Main.layoutManager.removeChrome(this._panel);
            this._panel.destroy();
        }
        this._panel = null;
        this._orb = null;
        this._label = null;
        this._state = null;
    }

    _onSignal(_conn, _sender, _path, _iface, signal, params) {
        if (!this._panel)
            return;
        switch (signal) {
        case 'StateChanged':
            this._setState(params.get_child_value(0).get_string()[0]);
            break;
        case 'Level':
            this._setLevel(params.get_child_value(0).get_double());
            break;
        case 'Transcript':
            this._setTranscript(params.get_child_value(0).get_string()[0]);
            break;
        case 'Reply':
            this._setReply(params.get_child_value(0).get_string()[0]);
            break;
        }
    }

    _setState(state) {
        if (!this._panel)
            return;
        switch (state) {
        case 'listening':
            this._stopPulse();
            this._setSingleLine();
            this._label.text = '';
            this._show();
            break;
        case 'thinking':
            this._show();
            this._startPulse();
            break;
        case 'answering':
            this._stopPulse();
            this._show();
            break;
        case 'idle':
            this._hide();
            break;
        default:
            return; // unknown state: ignore
        }
        this._state = state;
        this._updateIndicator();
    }

    _buildIndicator() {
        this._cancellable = new Gio.Cancellable();
        this._indicator = new PanelMenu.Button(0.5, 'bro', false);
        this._icon = new St.Icon({
            gicon: new Gio.FileIcon({
                file: Gio.File.new_for_path(`${this.path}/icons/bro-symbolic.svg`),
            }),
            style_class: 'system-status-icon',
        });
        this._indicator.add_child(this._icon);

        this._switchItem = new PopupMenu.PopupSwitchMenuItem('bro', false);
        this._statusItem = new PopupMenu.PopupMenuItem('', {reactive: false});
        this._openItem = new PopupMenu.PopupMenuItem('Open bro…');
        this._indicator.menu.addMenuItem(this._switchItem);
        this._indicator.menu.addMenuItem(this._statusItem);
        this._openSeparator = new PopupMenu.PopupSeparatorMenuItem();
        this._indicator.menu.addMenuItem(this._openSeparator);
        this._indicator.menu.addMenuItem(this._openItem);

        this._toggledId = this._switchItem.connect(
            'toggled', (_item, on) => this._onToggled(on));
        this._openActivateId = this._openItem.connect(
            'activate', () => this._openApp());
        this._menuOpenId = this._indicator.menu.connect(
            'open-state-changed', (_menu, open) => {
                if (!open || !this._openItem)
                    return;
                const available = this._appInfo() !== null;
                this._openItem.visible = available;
                this._openSeparator.visible = available;
            });

        this._updateIndicator();
        Main.panel.addToStatusArea('bro', this._indicator);
    }

    _appInfo() {
        return Gio.DesktopAppInfo.new(APP_DESKTOP_ID);
    }

    _openApp() {
        try {
            this._appInfo()?.launch([], global.create_app_launch_context(0, -1));
        } catch (e) {
            this._setError(e);
        }
    }

    // Name appeared or vanished: the only source of the running state.
    _setRunning(running) {
        if (!this._indicator)
            return;
        this._running = running;
        if (running)
            this._setStarting(false);
        else
            this._setStopping(false);
        this._error = null;
        this._updateIndicator();
    }

    _setStopping(stopping) {
        this._stopping = stopping;
        if (stopping)
            this._starting = false;
        this._armPendingTimeout();
    }

    _setStarting(starting) {
        this._starting = starting;
        if (starting)
            this._stopping = false;
        this._armPendingTimeout();
    }

    // What the switch shows: a stop in flight reads as off while the name
    // is still on the bus.
    _effectiveOn() {
        return this._stopping ? false : this._running || this._starting;
    }

    // One timer for "Starting…" and "Stopping…"; removed in disable().
    _armPendingTimeout() {
        if (this._startingTimeoutId) {
            GLib.source_remove(this._startingTimeoutId);
            this._startingTimeoutId = null;
        }
        if (!this._starting && !this._stopping)
            return;
        // A unit that starts and exits at once never owns the name, and a
        // stop may never be seen; stop showing the pending state.
        this._startingTimeoutId = GLib.timeout_add_seconds(
            GLib.PRIORITY_DEFAULT, STARTING_TIMEOUT_S, () => {
                this._startingTimeoutId = null;
                if (this._indicator) {
                    this._starting = false;
                    this._stopping = false;
                    this._updateIndicator();
                }
                return GLib.SOURCE_REMOVE;
            });
    }

    _setError(e) {
        if (!this._indicator)
            return;
        this._setStarting(false);
        this._setStopping(false);
        if (!(e instanceof GLib.Error)) {
            this._error = String(e);
        } else if (Gio.DBusError.get_remote_error(e) === NO_SUCH_UNIT) {
            this._error = "bro isn't installed. Run scripts/install.sh.";
        } else {
            Gio.DBusError.strip_remote_error(e);
            this._error = e.message;
        }
        this._updateIndicator();
    }

    _onToggled(on) {
        // setToggleState emits 'toggled' too; only a user flip may call systemd.
        if (this._syncing || !this._indicator ||
            on === this._effectiveOn())
            return;
        this._error = null;
        if (on)
            this._setStarting(true);
        else
            this._setStopping(true);
        this._updateIndicator();
        const cancellable = this._cancellable;
        Gio.DBus.session.call(
            SYSTEMD_NAME, SYSTEMD_PATH, SYSTEMD_MANAGER,
            on ? 'StartUnit' : 'StopUnit',
            new GLib.Variant('(ss)', [UNIT, 'replace']),
            GLib.VariantType.new('(o)'),
            Gio.DBusCallFlags.NONE, -1, cancellable,
            (conn, res) => {
                try {
                    conn.call_finish(res);
                } catch (e) {
                    // A reply from before a disable/enable must not touch the
                    // new indicator.
                    if (e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED) ||
                        !this._indicator || this._cancellable !== cancellable)
                        return;
                    this._setError(e);
                }
            });
    }

    _updateIndicator() {
        if (!this._indicator)
            return;
        this._icon.remove_style_class_name('bro-indicator-off');
        this._icon.remove_style_class_name('bro-indicator-active');
        // St does not parse CSS opacity; dim from code (Clutter 0-255).
        this._icon.opacity = this._running ? 255 : OFF_OPACITY;
        if (!this._running)
            this._icon.add_style_class_name('bro-indicator-off');
        else if (this._state && this._state !== 'idle')
            this._icon.add_style_class_name('bro-indicator-active');

        // The switch shows the real state, except while a start is pending.
        const on = this._effectiveOn();
        this._syncing = true;
        this._switchItem.setToggleState(on);
        this._syncing = false;

        if (this._error)
            this._statusItem.label.text = this._error;
        else if (this._stopping)
            this._statusItem.label.text = 'Stopping…';
        else if (this._starting && !this._running)
            this._statusItem.label.text = 'Starting…';
        else if (this._running)
            this._statusItem.label.text = 'Listening for "bro"';
        else
            this._statusItem.label.text = 'Off';
    }

    _show() {
        this._fadeToken++; // cancels any pending fade-out completion
        this._panel.remove_all_transitions();
        this._panel.show();
        this._reposition();
        this._panel.ease({
            opacity: 255,
            duration: FADE_IN_MS,
            mode: Clutter.AnimationMode.EASE_OUT_QUAD,
        });
    }

    _hide() {
        if (!this._panel.visible)
            return;
        const token = ++this._fadeToken;
        this._stopPulse();
        this._panel.remove_all_transitions();
        this._panel.ease({
            opacity: 0,
            duration: FADE_OUT_MS,
            mode: Clutter.AnimationMode.EASE_OUT_QUAD,
            onComplete: () => {
                if (this._panel && token === this._fadeToken)
                    this._panel.hide();
            },
        });
    }

    _setLevel(level) {
        if (this._state !== 'listening' || !this._orb)
            return;
        const clamped = Math.min(Math.max(level, 0), 1);
        const scale = 1.0 + clamped * (MAX_SCALE - 1.0);
        this._orb.remove_all_transitions();
        this._orb.ease({
            scale_x: scale,
            scale_y: scale,
            duration: LEVEL_EASE_MS,
            mode: Clutter.AnimationMode.LINEAR,
        });
    }

    _setTranscript(text) {
        if (this._state !== 'listening' && this._state !== 'thinking')
            return;
        const chars = Array.from(text);
        this._label.text = chars.length > TRANSCRIPT_MAX_CHARS
            ? `${chars.slice(0, TRANSCRIPT_MAX_CHARS).join('')}…`
            : text;
    }

    _setReply(text) {
        // Reply arrives just before StateChanged('answering'); show it at once.
        this._label.style =
            `max-width: ${LABEL_MAX_WIDTH}px; max-height: ${REPLY_MAX_HEIGHT}px;`;
        this._label.clutter_text.set({
            line_wrap: true,
            line_wrap_mode: Pango.WrapMode.WORD_CHAR,
            ellipsize: Pango.EllipsizeMode.END,
        });
        this._label.text = text;
    }

    _setSingleLine() {
        this._label.style = `max-width: ${LABEL_MAX_WIDTH}px;`;
        this._label.clutter_text.set({line_wrap: false});
    }

    _startPulse() {
        this._orb.remove_all_transitions();
        this._orb.set({scale_x: 1.0, scale_y: 1.0});
        this._orb.ease({
            scale_x: PULSE_SCALE,
            scale_y: PULSE_SCALE,
            duration: PULSE_MS,
            mode: Clutter.AnimationMode.EASE_IN_OUT_SINE,
            repeatCount: -1,
            autoReverse: true,
        });
    }

    _stopPulse() {
        if (!this._orb)
            return;
        this._orb.remove_all_transitions();
        this._orb.set({scale_x: 1.0, scale_y: 1.0});
    }

    _reposition() {
        if (!this._panel)
            return;
        const monitor = Main.layoutManager.primaryMonitor;
        if (!monitor || this._panel.width === 0)
            return;
        this._panel.set_position(
            monitor.x + monitor.width - this._panel.width - MARGIN,
            monitor.y + Main.panel.height + 8);
    }
}
