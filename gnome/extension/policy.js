// Shell-independent authorization. No client-supplied window identifiers are used.
export const APP_ID = 'ing.ovenl.rolling_pin.gnome';
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const TITLE = /^ing[.]ovenl[.]rolling_pin:([0-9a-f-]{36}):([0-9a-f-]{36})$/;

export class PolicyError extends Error {}

// Kept pure so native role policy regressions can be covered without a Shell.
export function useDockRole(desired) {
    // Output-sized roots must bypass Mutter's NORMAL-window workarea
    // constraints even after the client permits keyboard interaction.
    return !desired.menu || !desired.keyboard;
}

// Mutter's mapped inhibition is reference-counted. One extension-owned lease
// covers both temporary session locking and permanent ownership revocation.
export class MappingLease {
    constructor() {
        this.revoked = false;
        this._inhibited = false;
    }

    update(locked) {
        if (this.revoked || this._inhibited === locked)
            return null;
        this._inhibited = locked;
        return locked ? 'inhibit' : 'uninhibit';
    }

    revoke() {
        this.revoked = true;
        if (this._inhibited) return null;
        this._inhibited = true;
        return 'inhibit';
    }
}

function requireUuid(value) {
    if (typeof value !== 'string' || !UUID.test(value))
        throw new PolicyError('Expected a canonical lowercase UUID');
}

function requireGeometry(rect) {
    for (const axis of ['x', 'y']) {
        if (!Number.isInteger(rect[axis]) || Math.abs(rect[axis]) > 1000000)
            throw new PolicyError('Coordinates must be integers within +/-1000000');
    }
    for (const dimension of ['width', 'height']) {
        if (!Number.isInteger(rect[dimension]) || rect[dimension] < 1 || rect[dimension] > 65535)
            throw new PolicyError('Dimensions must be integers within 1..65535');
    }
    if (typeof rect.keyboard !== 'boolean' || typeof rect.menu !== 'boolean')
        throw new PolicyError('Keyboard and menu must be booleans');
}

export class Registry {
    constructor() {
        this._sessions = new Map();
    }

    register(principal, token) {
        requireUuid(token);
        if (!principal.sender?.startsWith(':') || !Number.isInteger(principal.pid) || principal.pid <= 0)
            throw new PolicyError('An authenticated unique bus owner and PID are required');
        if (this._sessions.has(token)) {
            this._session(principal, token);
            return 1;
        }
        if (this._sessions.size >= 16)
            throw new PolicyError('Session limit reached');
        this._sessions.set(token, {...principal, surfaces: new Map()});
        return 1;
    }

    _session(principal, token) {
        requireUuid(token);
        const session = this._sessions.get(token);
        if (!session || session.sender !== principal.sender || session.pid !== principal.pid)
            throw new PolicyError('Session does not belong to this caller');
        return session;
    }

    ping(principal, token) {
        this._session(principal, token);
        return true;
    }

    place(principal, token, surface, desired) {
        const session = this._session(principal, token);
        requireUuid(surface);
        requireGeometry(desired);
        let entry = session.surfaces.get(surface);
        if (!entry) {
            if (session.surfaces.size >= 64)
                throw new PolicyError('Surface limit reached');
            entry = {token, surface, pid: session.pid, sender: session.sender, desired: null};
            session.surfaces.set(surface, entry);
        }
        entry.desired = {...desired};
        return entry;
    }

    focus(principal, token, surface, time) {
        const session = this._session(principal, token);
        requireUuid(surface);
        const entry = session.surfaces.get(surface);
        if (!entry?.desired.keyboard)
            throw new PolicyError('Focus requires an existing keyboard-capable surface');
        if (!Number.isInteger(time) || time < 0 || time > 0xffffffff)
            throw new PolicyError('Focus requires an unsigned compositor timestamp');
        return entry;
    }

    match(window, boundEntry = undefined) {
        if (!window.native || window.appId !== APP_ID)
            return null;
        const parts = TITLE.exec(window.title ?? '');
        if (!parts)
            return null;
        const session = this._sessions.get(parts[1]);
        if (!session || session.pid !== window.pid)
            return null;
        const entry = session.surfaces.get(parts[2]) ?? null;
        // A native window's authenticated capability is immutable. A title that
        // names another valid surface (or a replacement registration with the
        // same UUID) must revoke the old claim rather than transfer privileges.
        if (boundEntry !== undefined && boundEntry !== entry)
            return null;
        return entry;
    }

    release(principal, token, surface) {
        const session = this._session(principal, token);
        requireUuid(surface);
        const entry = session.surfaces.get(surface);
        session.surfaces.delete(surface);
        return entry ? [entry] : [];
    }

    unregister(principal, token) {
        const session = this._session(principal, token);
        this._sessions.delete(token);
        return [...session.surfaces.values()];
    }

    dropSender(sender) {
        const removed = [];
        for (const [token, session] of this._sessions) {
            if (session.sender === sender) {
                this._sessions.delete(token);
                removed.push(...session.surfaces.values());
            }
        }
        return removed;
    }

    clear() {
        const removed = [...this._sessions.values()].flatMap(s => [...s.surfaces.values()]);
        this._sessions.clear();
        return removed;
    }
}
