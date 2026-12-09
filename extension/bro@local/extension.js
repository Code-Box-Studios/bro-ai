import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import Graphene from 'gi://Graphene';
import Pango from 'gi://Pango';
import St from 'gi://St';

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';

const BUS_NAME = 'dev.bro.Assistant';
const OBJECT_PATH = '/dev/bro/Assistant';
const INTERFACE = 'dev.bro.Assistant';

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
        // A bro that crashed or was killed never says 'idle'; its bus name
        // vanishing is the last word.
        this._watchId = Gio.bus_watch_name(Gio.BusType.SESSION,
            BUS_NAME, Gio.BusNameWatcherFlags.NONE, null,
            () => this._setState('idle'));
    }

    disable() {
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
