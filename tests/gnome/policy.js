// Runs in GJS without importing Shell or opening a D-Bus connection.
import {MappingLease, Registry, useDockRole} from '../../gnome/extension/policy.js';

let passed = 0;
function test(name, body) {
    try { body(); passed++; print(`ok ${passed} - ${name}`); }
    catch (error) { throw new Error(`${name}: ${error.message}`); }
}
function equal(actual, expected) {
    if (JSON.stringify(actual) !== JSON.stringify(expected))
        throw new Error(`expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
}
function rejects(body) {
    let rejected = false;
    try { body(); } catch { rejected = true; }
    equal(rejected, true);
}
const token = '11111111-1111-4111-8111-111111111111';
const surface = '22222222-2222-4222-8222-222222222222';
const owner = {sender: ':1.4', pid: 4242};
const geometry = {x: -1280, y: 0, width: 1280, height: 720, keyboard: false, menu: false};
const candidate = {pid: 4242, native: true, appId: 'ing.ovenl.rolling_pin.gnome',
    title: `ing.ovenl.rolling_pin:${token}:${surface}`};
function prepared() {
    const registry = new Registry();
    registry.register(owner, token);
    registry.place(owner, token, surface, geometry);
    return registry;
}

test('a token cannot be reused by a different unique bus name or PID', () => {
    const registry = prepared();
    rejects(() => registry.register({sender: ':1.5', pid: 4242}, token));
    rejects(() => registry.ping({sender: ':1.4', pid: 4243}, token));
    rejects(() => registry.release({sender: ':1.5', pid: 4242}, token, surface));
    equal(registry.ping(owner, token), true);
});
test('only exact native window credentials and both UUIDs authorize a window', () => {
    const registry = prepared();
    equal(registry.match(candidate)?.desired, geometry);
    for (const changed of [{pid: 4243}, {native: false}, {appId: 'rolling-pin'},
        {title: `${candidate.title}:extra`}, {title: candidate.title.toUpperCase()},
        {title: `ing.ovenl.rolling_pin:${token}:33333333-3333-4333-8333-333333333333`}])
        equal(registry.match({...candidate, ...changed}), null);
});
test('malformed UUIDs and out-of-range geometry fail without changing desired placement', () => {
    const registry = prepared();
    for (const bad of [{x: 1000001}, {y: -1000001}, {width: 0}, {height: 65536},
        {width: 1.5}, {x: NaN}, {keyboard: 1}, {menu: undefined}])
        rejects(() => registry.place(owner, token, surface, {...geometry, ...bad}));
    rejects(() => registry.register(owner, 'not-a-uuid'));
    rejects(() => registry.place(owner, token, 'not-a-uuid', geometry));
    equal(registry.match(candidate)?.desired, geometry);
    registry.place(owner, token, surface, {...geometry, x: -1000000, y: 1000000, width: 65535, height: 1});
});
test('session and surface limits reject new entries but permit existing updates', () => {
    const registry = prepared();
    for (let i = 2; i <= 16; i++)
        registry.register(owner, `${String(i).padStart(8, '0')}-1111-4111-8111-111111111111`);
    rejects(() => registry.register(owner, '99999999-1111-4111-8111-111111111111'));
    for (let i = 1; i < 64; i++)
        registry.place(owner, token, `${String(i).padStart(8, '0')}-2222-4222-8222-222222222222`, geometry);
    rejects(() => registry.place(owner, token, '99999999-2222-4222-8222-222222222222', geometry));
    registry.place(owner, token, surface, {...geometry, keyboard: true});
    equal(registry.match(candidate)?.desired.keyboard, true);
});
test('owner disappearance removes only that sender and invalidates its window credentials', () => {
    const registry = prepared();
    const other = {sender: ':1.5', pid: 5000};
    const otherToken = '33333333-3333-4333-8333-333333333333';
    registry.register(other, otherToken);
    const removed = registry.dropSender(':1.4');
    equal(removed.length, 1);
    equal(registry.match(candidate), null);
    rejects(() => registry.ping(owner, token));
    equal(registry.ping(other, otherToken), true);
});
test('release and unregister revoke authorization before cleanup callbacks run', () => {
    const registry = prepared();
    equal(registry.release(owner, token, surface).length, 1);
    equal(registry.match(candidate), null);
    registry.place(owner, token, surface, geometry);
    equal(registry.unregister(owner, token).length, 1);
    equal(registry.match(candidate), null);
    rejects(() => registry.ping(owner, token));
});
test('an existing window cannot switch to a different valid surface or replacement registration', () => {
    const registry = prepared();
    const originalEntry = registry.match(candidate);
    // Ordinary placement changes preserve the same surface capability.
    registry.place(owner, token, surface, {...geometry, keyboard: true});
    equal(registry.match(candidate, originalEntry)?.desired.keyboard, true);
    const secondSurface = '33333333-3333-4333-8333-333333333333';
    registry.place(owner, token, secondSurface, geometry);
    const retitled = {...candidate, title: `ing.ovenl.rolling_pin:${token}:${secondSurface}`};
    equal(registry.match(retitled) !== null, true);
    // A real Meta.Window already owned by originalEntry must be hidden here,
    // even though the new title is independently valid for a fresh window.
    equal(registry.match(retitled, originalEntry), null);
    registry.release(owner, token, surface);
    registry.place(owner, token, surface, geometry);
    equal(registry.match(candidate) !== null, true);
    equal(registry.match(candidate, originalEntry), null);
});
test('shared output roots retain unconstrained placement when keyboard capability is enabled', () => {
    // Native Shell 50 evidence: promoting the full-output root to NORMAL added
    // the 32px panel workarea offset to an image requested at global y=190.
    // Keyboard capability must not change the root into that constrained role.
    equal(useDockRole({...geometry, keyboard: false}), true);
    equal(useDockRole({...geometry, keyboard: true}), true);
    equal(useDockRole({...geometry, keyboard: false, menu: true}), true);
});
test('repeated lock updates acquire one inhibit and unlock releases it without losing the session', () => {
    const registry = prepared();
    const lease = new MappingLease();
    equal([lease.update(false), lease.update(true), lease.update(true),
        lease.update(false), lease.update(false)], [null, 'inhibit', null, 'uninhibit', null]);
    equal(registry.ping(owner, token), true);
    equal(registry.match(candidate)?.desired, geometry);
    equal([lease.update(true), lease.update(false)], ['inhibit', 'uninhibit']);
});
test('release while locked transfers the inhibit to permanent revocation without unhide or double acquire', () => {
    const lease = new MappingLease();
    equal([lease.update(true), lease.revoke(), lease.update(false), lease.revoke()],
        ['inhibit', null, null, null]);
    equal(lease.revoked, true);
    const initiallyVisible = new MappingLease();
    equal([initiallyVisible.revoke(), initiallyVisible.update(true), initiallyVisible.update(false)],
        ['inhibit', null, null]);
});
print(`${passed} policy tests passed`);
