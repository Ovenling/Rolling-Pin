// Run only with: dbus-run-session -- gjs -m tests/gnome/bridge.js
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import {Bridge, BUS_NAME, OBJECT_PATH, INTERFACE} from '../../gnome/extension/bridge.js';

const loop = new GLib.MainLoop(null, false);
const connections = [];
function connect() {
    const connection = Gio.DBusConnection.new_for_address_sync(
        GLib.getenv('DBUS_SESSION_BUS_ADDRESS'),
        Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
        null, null);
    connections.push(connection);
    return connection;
}
function call(connection, method, type, args, output = '()') {
    return new Promise((resolve, reject) => connection.call(BUS_NAME, OBJECT_PATH, INTERFACE,
        method, new GLib.Variant(type, args), new GLib.VariantType(output),
        Gio.DBusCallFlags.NONE, 3000, null, (source, result) => {
            try { resolve(source.call_finish(result).deep_unpack()); }
            catch (error) { reject(error); }
        }));
}
function equal(actual, expected) {
    if (JSON.stringify(actual) !== JSON.stringify(expected))
        throw new Error(`expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
}
async function rejects(promise) {
    try { await promise; } catch { return; }
    throw new Error('Unauthorized or invalid request succeeded');
}
async function run() {
    const server = connect();
    const owner = connect();
    const stranger = connect();
    let removals = 0;
    const focusRequests = [];
    const expectedPid = new Gio.Credentials().get_unix_pid();
    const bridge = new Bridge(server, {
        place: entry => entry.pid === expectedPid && entry.sender === owner.get_unique_name() && entry.desired.x !== 71,
        release: entries => { removals += entries.length; },
        focus: (entry, time) => {
            focusRequests.push({surface: entry.surface, time, sender: entry.sender});
            return time === 12345;
        },
        failed: error => { throw error; },
    });
    await bridge.start();
    const token = '11111111-1111-4111-8111-111111111111';
    const surface = '22222222-2222-4222-8222-222222222222';
    equal(await call(owner, 'Register', '(s)', [token], '(u)'), [1]);
    equal(await call(owner, 'Ping', '(s)', [token], '(b)'), [true]);
    await rejects(call(stranger, 'Register', '(s)', [token], '(u)'));
    await rejects(call(stranger, 'Ping', '(s)', [token], '(b)'));
    await rejects(call(stranger, 'Place', '(ssiiuubb)',
        [token, surface, 0, 0, 100, 100, false, false], '(b)'));
    equal(await call(owner, 'Place', '(ssiiuubb)',
        [token, surface, -1280, 0, 1280, 720, false, false], '(b)'), [true]);
    // Passive windows cannot gain focus; the adapter must not even receive the
    // request until authenticated keyboard capability is explicitly granted.
    await rejects(call(owner, 'Focus', '(ssu)', [token, surface, 12345], '(b)'));
    equal(focusRequests.length, 0);
    await call(owner, 'Place', '(ssiiuubb)',
        [token, surface, -1280, 0, 1280, 720, true, false], '(b)');
    equal(focusRequests.length, 0);
    await rejects(call(stranger, 'Focus', '(ssu)', [token, surface, 12345], '(b)'));
    equal(focusRequests.length, 0);
    equal(await call(owner, 'Focus', '(ssu)', [token, surface, 12345], '(b)'), [true]);
    equal(focusRequests, [{surface, time: 12345, sender: owner.get_unique_name()}]);
    equal(await call(owner, 'Focus', '(ssu)', [token, surface, 12346], '(b)'), [false]);
    await rejects(call(owner, 'Focus', '(ssu)',
        [token, '99999999-9999-4999-8999-999999999999', 12345], '(b)'));
    equal(await call(owner, 'Place', '(ssiiuubb)',
        [token, surface, 71, 0, 1280, 720, false, false], '(b)'), [false]);
    await rejects(call(owner, 'Place', '(ssiiuubb)',
        [token, surface, 0, 0, 0, 720, false, false], '(b)'));
    await rejects(call(stranger, 'Release', '(ss)', [token, surface]));
    await rejects(call(stranger, 'Unregister', '(s)', [token]));
    equal(removals, 0);
    await call(owner, 'Release', '(ss)', [token, surface]);
    equal(removals, 1);
    await rejects(call(owner, 'Focus', '(ssu)', [token, surface, 12345], '(b)'));
    equal(focusRequests.length, 2);
    await call(owner, 'Place', '(ssiiuubb)', [token, surface, 0, 0, 100, 100, false, false], '(b)');
    owner.close_sync(null);
    // The bus signal is processed before this subsequent method completes.
    for (let i = 0; i < 10 && removals !== 2; i++) {
        await new Promise(resolve => GLib.timeout_add(GLib.PRIORITY_DEFAULT, 10, () => {
            resolve(); return GLib.SOURCE_REMOVE;
        }));
    }
    equal(removals, 2);
    equal(await call(stranger, 'Register', '(s)', [token], '(u)'), [1]);
    await call(stranger, 'Place', '(ssiiuubb)', [token, surface, 0, 0, 100, 100, false, false], '(b)');
    await call(stranger, 'Unregister', '(s)', [token]);
    equal(removals, 3);
    await rejects(call(stranger, 'Ping', '(s)', [token], '(b)'));
    await call(stranger, 'Register', '(s)', [token], '(u)');
    await call(stranger, 'Place', '(ssiiuubb)', [token, surface, 0, 0, 100, 100, false, false], '(b)');
    bridge.stop();
    equal(removals, 4);
    await rejects(call(stranger, 'Ping', '(s)', [token], '(b)'));
    print('Private D-Bus bridge tests passed (real unique senders and bus PID authentication)');
}
let failure;
run().catch(error => { failure = error; }).finally(() => loop.quit());
loop.run();
for (const connection of connections) {
    if (!connection.is_closed()) connection.close_sync(null);
}
if (failure) throw failure;
