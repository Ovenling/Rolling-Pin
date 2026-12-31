// Test-only RPC client. The harness supplies an owned bus and a headless Shell
// explicitly started in test unsafe mode; never use this against a live desktop.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

if (!GLib.getenv('ROLLING_PIN_PRIVATE_COMPOSITOR_TEST') ||
    !GLib.getenv('DBUS_SESSION_BUS_ADDRESS')?.startsWith('unix:path=/tmp/rpcomp-'))
    throw new Error('an explicitly owned Rolling Pin test bus is required');
const connection = Gio.DBus.session;

const [action, value] = ARGV;
if (action === 'eval') {
    const [ok, result] = connection.call_sync('org.gnome.Shell', '/org/gnome/Shell',
        'org.gnome.Shell', 'Eval', new GLib.Variant('(s)', [value]),
        new GLib.VariantType('(bs)'), Gio.DBusCallFlags.NONE, 10000, null).deep_unpack();
    if (!ok) throw new Error(result);
    print(result || 'null');
} else if (action === 'screenshot') {
    const [ok, filename] = connection.call_sync('org.gnome.Shell.Screenshot',
        '/org/gnome/Shell/Screenshot', 'org.gnome.Shell.Screenshot', 'Screenshot',
        new GLib.Variant('(bbs)', [false, false, value]), new GLib.VariantType('(bs)'),
        Gio.DBusCallFlags.NONE, 10000, null).deep_unpack();
    if (!ok) throw new Error('private Shell screenshot failed');
    print(JSON.stringify(filename));
} else {
    throw new Error(`unknown test action ${action}`);
}
