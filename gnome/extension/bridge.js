import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import {PolicyError, Registry} from './policy.js';

export const BUS_NAME = 'ing.ovenl.rolling_pin.bridge1';
export const INTERFACE = BUS_NAME;
export const OBJECT_PATH = '/ing/ovenl/rolling_pin/bridge1';

const XML = `<node><interface name="${INTERFACE}">
  <method name="Register"><arg type="s" direction="in"/><arg type="u" direction="out"/></method>
  <method name="Place">
    <arg type="s" direction="in"/><arg type="s" direction="in"/>
    <arg type="i" direction="in"/><arg type="i" direction="in"/>
    <arg type="u" direction="in"/><arg type="u" direction="in"/>
    <arg type="b" direction="in"/><arg type="b" direction="in"/>
    <arg type="b" direction="out"/>
  </method>
  <method name="Release"><arg type="s" direction="in"/><arg type="s" direction="in"/></method>
  <method name="Focus"><arg type="s" direction="in"/><arg type="s" direction="in"/>
    <arg type="u" direction="in"/><arg type="b" direction="out"/></method>
  <method name="Ping"><arg type="s" direction="in"/><arg type="b" direction="out"/></method>
  <method name="Unregister"><arg type="s" direction="in"/></method>
</interface></node>`;

// Gio's *Async entry points retain the invocation (and therefore its real sender).
// PID resolution is asynchronous, bounded and cancelled when the extension stops.
export class Bridge {
    constructor(connection, callbacks) {
        this.registry = new Registry();
        this._connection = connection;
        this._callbacks = callbacks;
        this._pending = new Set();
        this._running = false;
        this._ownerId = 0;
        this._signalId = 0;
        this._closedId = 0;
    }

    start() {
        this._running = true;
        this._cancellable = new Gio.Cancellable();
        this._object = Gio.DBusExportedObject.wrapJSObject(XML, this);
        this._object.export(this._connection, OBJECT_PATH);
        this._signalId = this._connection.signal_subscribe('org.freedesktop.DBus',
            'org.freedesktop.DBus', 'NameOwnerChanged', '/org/freedesktop/DBus',
            null, Gio.DBusSignalFlags.NONE, (_c, _s, _p, _i, _m, parameters) => {
                const [name, oldOwner, newOwner] = parameters.deep_unpack();
                if (name.startsWith(':') && oldOwner && !newOwner) {
                    for (const request of this._pending) {
                        if (request.sender === name) request.alive = false;
                    }
                    this._release(this.registry.dropSender(name));
                }
            });
        this._closedId = this._connection.connect('closed', () => this._fail(new Error('Session bus closed')));
        return new Promise((resolve, reject) => {
            this._ownerId = Gio.bus_own_name_on_connection(this._connection, BUS_NAME,
                Gio.BusNameOwnerFlags.NONE, () => resolve(), () => {
                    const error = new Error('Could not own Rolling Pin bridge bus name');
                    reject(error);
                    this._fail(error);
                });
        });
    }

    _release(entries) {
        try { this._callbacks.release(entries); }
        catch (error) { this._fail(error); }
    }

    _fail(error) {
        if (!this._running) return;
        this.stop();
        this._callbacks.failed(error);
    }

    stop() {
        if (!this._running) return;
        this._running = false;
        this._cancellable.cancel();
        for (const request of this._pending) request.alive = false;
        // Revoke before cleanup: no new window can acquire Shell privileges.
        const entries = this.registry.clear();
        try { this._callbacks.release(entries); }
        finally {
            if (this._signalId) this._connection.signal_unsubscribe(this._signalId);
            if (this._closedId) this._connection.disconnect(this._closedId);
            if (this._ownerId) Gio.bus_unown_name(this._ownerId);
            this._object?.unexport();
            this._object = null;
            this._ownerId = this._signalId = this._closedId = 0;
        }
    }

    _pid(sender) {
        return new Promise((resolve, reject) => this._connection.call(
            'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
            'GetConnectionUnixProcessID', new GLib.Variant('(s)', [sender]),
            new GLib.VariantType('(u)'), Gio.DBusCallFlags.NONE, 2000,
            this._cancellable, (connection, result) => {
                try { resolve(connection.call_finish(result).deep_unpack()[0]); }
                catch (error) { reject(new PolicyError(`Caller authentication failed: ${error.message}`)); }
            }));
    }

    async _invoke(invocation, resultType, body) {
        const request = {sender: invocation.get_sender(), alive: true};
        try {
            if (!this._running || this._pending.size >= 64)
                throw new PolicyError('Bridge unavailable or busy');
            this._pending.add(request);
            const pid = await this._pid(request.sender);
            if (!this._running || !request.alive)
                throw new PolicyError('Caller or bridge disappeared');
            const result = body({sender: request.sender, pid});
            invocation.return_value(new GLib.Variant(resultType, result));
        } catch (error) {
            invocation.return_dbus_error(`${INTERFACE}.Error`, error.message);
            if (!(error instanceof PolicyError)) this._fail(error);
        } finally {
            this._pending.delete(request);
        }
    }

    RegisterAsync([token], invocation) {
        this._invoke(invocation, '(u)', principal => [this.registry.register(principal, token)]);
    }

    PlaceAsync([token, surface, x, y, width, height, keyboard, menu], invocation) {
        this._invoke(invocation, '(b)', principal => {
            const entry = this.registry.place(principal, token, surface, {x, y, width, height, keyboard, menu});
            return [this._callbacks.place(entry)];
        });
    }

    ReleaseAsync([token, surface], invocation) {
        this._invoke(invocation, '()', principal => {
            this._release(this.registry.release(principal, token, surface));
            return [];
        });
    }

    FocusAsync([token, surface, time], invocation) {
        this._invoke(invocation, '(b)', principal => {
            const entry = this.registry.focus(principal, token, surface, time);
            return [this._callbacks.focus(entry, time)];
        });
    }

    PingAsync([token], invocation) {
        this._invoke(invocation, '(b)', principal => [this.registry.ping(principal, token)]);
    }

    UnregisterAsync([token], invocation) {
        this._invoke(invocation, '()', principal => {
            this._release(this.registry.unregister(principal, token));
            return [];
        });
    }
}
