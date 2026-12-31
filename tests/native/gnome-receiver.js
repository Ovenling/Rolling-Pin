// Real native Wayland clipboard consumer, only inside the owned test session.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Gtk from 'gi://Gtk?version=4.0';
import System from 'system';

if (GLib.getenv('ROLLING_PIN_PRIVATE_COMPOSITOR_TEST') !== '1' ||
    !GLib.getenv('DBUS_SESSION_BUS_ADDRESS')?.startsWith('unix:path=/tmp/rpcomp-') ||
    !(ARGV.length === 1 || (ARGV.length === 2 && ARGV[1] === '--idle')))
    throw new Error('This receiver requires an owned private compositor test');

Gtk.init();
const loop = new GLib.MainLoop(null, false);
const window = new Gtk.Window({title: 'Rolling Pin native clipboard receiver',
    default_width: 640, default_height: 440});
window.set_child(new Gtk.Label({label: 'Native Wayland clipboard receiver'}));
const keys = new Gtk.EventControllerKey();
keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE);
keys.connect('key-pressed', (_controller, keyval) => {
    print(`Native receiver key pressed: ${keyval}`);
    return false;
});
window.add_controller(keys);
let reading = false;
window.connect('notify::is-active', () => {
    print(`Native receiver focus changed: ${window.is_active}`);
    if (!window.is_active || reading || ARGV[1] === '--idle')
        return;
    reading = true;
    window.get_display().get_clipboard().read_async(['image/png'],
        GLib.PRIORITY_DEFAULT, null, (clipboard, result) => {
            try {
                const [stream, mime] = clipboard.read_finish(result);
                if (mime !== 'image/png')
                    throw new Error(`Unexpected clipboard type: ${mime}`);
                const output = Gio.File.new_for_path(ARGV[0]).replace(null, false,
                    Gio.FileCreateFlags.PRIVATE, null);
                output.splice_async(stream,
                    Gio.OutputStreamSpliceFlags.CLOSE_SOURCE | Gio.OutputStreamSpliceFlags.CLOSE_TARGET,
                    GLib.PRIORITY_DEFAULT, null, (target, completed) => {
                        try {
                            target.splice_finish(completed);
                            window.destroy();
                            loop.quit();
                        } catch (error) {
                            logError(error);
                            System.exit(1);
                        }
                    });
            } catch (error) {
                logError(error);
                System.exit(1);
            }
        });
});
GLib.timeout_add(GLib.PRIORITY_DEFAULT, 10000, () => {
    if (ARGV[1] === '--idle') return GLib.SOURCE_CONTINUE;
    printerr('Native clipboard receiver timed out waiting for focus or PNG');
    System.exit(1);
});
window.present();
loop.run();
