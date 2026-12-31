/* SPDX-License-Identifier: MIT
 * MIT License
 *
 * Copyright (c) 2026 Yan Li
 *
 * Permission is hereby granted, free of charge, to any person obtaining a copy
 * of this software and associated documentation files (the "Software"), to deal
 * in the Software without restriction, including without limitation the rights
 * to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
 * copies of the Software, and to permit persons to whom the Software is
 * furnished to do so, subject to the following conditions:
 *
 * The above copyright notice and this permission notice shall be included in all
 * copies or substantial portions of the Software.
 *
 * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
 * IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
 * FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
 * AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
 * LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
 * OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
 * SOFTWARE.
 */
import Gio from 'gi://Gio';
import Meta from 'gi://Meta';
import {Extension, InjectionManager} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {Bridge} from './bridge.js';
import {MappingLease, useDockRole} from './policy.js';

export default class RollingPinExtension extends Extension {
    enable() {
        this._owned = new Map();
        this._mappingLeases = new WeakMap();
        this._locked = Main.sessionMode.isLocked || !!Main.screenShield?.locked;
        this._animationWindows = new WeakSet();
        this._applying = new Set();
        this._injections = new InjectionManager();
        const extension = this;
        // Shell 50's map, minimize, destroy and size-change paths all use this
        // predicate before creating snapshots. Preserve the original for everyone else.
        this._injections.overrideMethod(Main.wm, '_shouldAnimateActor', original => function (actor, ...args) {
            const window = actor.get_meta_window();
            if (extension._animationWindows.has(window)) return false;
            return original.call(this, actor, ...args);
        });
        this._bridge = new Bridge(Gio.DBus.session, {
            place: entry => this._place(entry),
            focus: (entry, time) => this._focus(entry, time),
            release: entries => this._release(entries),
            failed: error => {
                console.error(`Rolling Pin bridge stopped: ${error.message}`);
                this.disable();
            },
        });
        this._createdId = global.display.connect('window-created', (_display, window) => {
            this._guard(() => this._consider(window));
        });
        this._sessionModeId = Main.sessionMode.connect('updated', () => {
            this._guard(() => this._syncSessionMode());
        });
        this._screenLockId = Main.screenShield?.connect('locked-changed', () => {
            this._guard(() => this._syncSessionMode());
        }) ?? 0;
        this._bridge.start().catch(error => {
            console.error(`Rolling Pin could not start: ${error.message}`);
            this.disable();
        });
    }

    disable() {
        if (this._screenLockId) Main.screenShield.disconnect(this._screenLockId);
        this._screenLockId = 0;
        if (this._sessionModeId) Main.sessionMode.disconnect(this._sessionModeId);
        this._sessionModeId = 0;
        if (this._createdId) global.display.disconnect(this._createdId);
        this._createdId = 0;
        // Stop revokes registrations and hides windows before restoring Shell hooks.
        try { this._bridge?.stop(); }
        catch (error) { console.error(`Rolling Pin cleanup failed: ${error.message}`); }
        this._bridge = null;
        if (this._owned) {
            for (const window of [...this._owned.keys()]) {
                try { this._hide(window); }
                catch (error) { console.error(`Rolling Pin could not hide a window: ${error.message}`); }
            }
        }
        this._injections?.clear();
        this._injections = null;
    }

    _guard(body) {
        try { body(); }
        catch (error) {
            console.error(`Rolling Pin window policy failed: ${error.message}`);
            this.disable();
        }
    }

    _match(window, boundEntry = undefined) {
        return this._bridge?.registry.match({
            native: window.get_client_type() === Meta.WindowClientType.WAYLAND,
            pid: window.get_pid(),
            appId: window.get_wm_class(),
            title: window.get_title(),
        }, boundEntry) ?? null;
    }

    _consider(window) {
        // A released or invalidated native window cannot reacquire privileges by
        // changing back to a valid title or racing another Place invocation.
        if (this._mappingLeases.get(window)?.revoked) return false;
        const state = this._owned.get(window);
        const entry = this._match(window, state?.entry);
        if (!entry) {
            if (state) this._hide(window);
            return false;
        }
        // Exactly one native root may claim a registered surface. Duplicate titles
        // must not multiply privileged windows beyond the surface bound.
        for (const [other, otherState] of this._owned) {
            if (other !== window && otherState.entry === entry) {
                this._animationWindows.add(window);
                this._hide(window);
                return false;
            }
        }
        if (!state) {
            const signals = [];
            this._owned.set(window, {entry, signals});
            this._mappingLeases.set(window, new MappingLease());
            this._animationWindows.add(window);
            for (const signal of ['notify::title', 'notify::wm-class']) {
                signals.push(window.connect(signal, () => this._guard(() => this._consider(window))));
            }
            signals.push(window.connect('unmanaged', () => this._forget(window)));
        }
        return this._apply(window, entry);
    }

    _place(entry) {
        let ready = false;
        for (const window of global.display.list_all_windows()) {
            if (this._match(window) === entry)
                ready = this._consider(window) || ready;
        }
        return ready;
    }

    _focus(entry, time) {
        if (this._locked || !entry.desired.keyboard) return false;
        for (const [window, state] of this._owned) {
            if (state.entry !== entry || this._mappingLeases.get(window)?.revoked)
                continue;
            if (this._match(window, state.entry) !== entry) {
                this._hide(window);
                return false;
            }
            // Native DOCK windows do not receive Mutter's automatic click focus.
            // The client carries an actual pointer press's compositor time,
            // including when returning focus from its own closing menu. Place and
            // keyboard capability changes never focus a window.
            window.focus(time);
            return true;
        }
        return false;
    }

    _apply(window, entry) {
        if (!this._syncMapping(window)) return false;
        if (this._applying.has(window)) return false;
        this._applying.add(window);
        try {
            const rect = entry.desired;
            // Shared output roots remain DOCK to bypass the panel workarea.
            // Keyboard capability never activates a root automatically; native
            // click-focus behavior is qualified independently. Keyboard-capable
            // menus may use NORMAL, with exact geometry checked after the change.
            const type = useDockRole(rect) ? Meta.WindowType.DOCK : Meta.WindowType.NORMAL;
            if (window.get_window_type() !== type) window.set_type(type);
            window.hide_from_window_list();
            const frame = window.get_frame_rect();
            if (!this._sameRect(frame, rect))
                window.move_resize_frame(false, rect.x, rect.y, rect.width, rect.height);
            // window-created can run before Mutter has added the native window
            // to its stack. Even make_above() raises internally. Keep the early
            // passive role and configure geometry, but wait for actual actor
            // mapping before stack operations; the transparent Place loop retries.
            const actor = window.get_compositor_private();
            if (!actor?.is_mapped()) return false;
            if (!window.is_on_all_workspaces()) window.stick();
            if (!window.is_above()) window.make_above();
            if (rect.menu) window.raise();
            // Wayland resizing is asynchronous: returning true before the client
            // committed the requested size could expose the first image elsewhere.
            // window-created may precede the committed app ID/title. In that
            // case the transparent preparation map can already be animating
            // when Place discovers it. Shell's async map path can resume after
            // an overview wait, so do not manually complete it early: wait for
            // the existing animation before permitting any image presentation.
            const animating = actor && ['_mapping', '_minimizing', '_unminimizing', '_destroying']
                .some(name => Main.wm[name]?.has(actor));
            return !!actor && !animating && this._sameRect(window.get_frame_rect(), rect);
        } finally {
            this._applying.delete(window);
        }
    }

    _sameRect(a, b) {
        return a.x === b.x && a.y === b.y && a.width === b.width && a.height === b.height;
    }

    _syncSessionMode() {
        // Shell pops unlock-dialog before its unlock animation completes; keep
        // the lease until screenShield also confirms that the lock has ended.
        this._locked = Main.sessionMode.isLocked || !!Main.screenShield?.locked;
        // Only the already authenticated set is affected. Session registrations
        // and the bridge bus owner remain alive through unlock-dialog.
        for (const window of this._owned.keys()) this._syncMapping(window);
    }

    _syncMapping(window) {
        const lease = this._mappingLeases.get(window);
        if (!lease || lease.revoked) return false;
        this._mappingAction(window, lease.update(this._locked));
        return !this._locked;
    }

    _mappingAction(window, action) {
        if (action === 'inhibit') {
            // Mutter owns temporary visibility. Directly hiding an actor here
            // could leave it hidden if fast lock/unlock updates coalesce before
            // CALC_SHOWING and no subsequent native map transition is emitted.
            window.inhibit_mapped();
        } else if (action === 'uninhibit') {
            // Let Mutter decide whether the client is still mapped. Showing the
            // actor directly here could defeat a capture hold or manual hide.
            window.uninhibit_mapped();
        }
    }

    _hideActor(window) {
        const actor = window.get_compositor_private();
        actor?.remove_all_transitions();
        actor?.hide();
    }

    _forget(window) {
        const state = this._owned.get(window);
        if (!state) return;
        this._owned.delete(window);
        for (const id of state.signals) window.disconnect(id);
        // WeakSet retains animation suppression for Shell's subsequent destroy
        // signal without retaining the unmanaged Meta.Window itself.
    }

    _hide(window) {
        try {
            let lease = this._mappingLeases.get(window);
            if (!lease) {
                lease = new MappingLease();
                this._mappingLeases.set(window, lease);
            }
            try { this._mappingAction(window, lease.revoke()); }
            finally { this._hideActor(window); }
        } finally {
            this._forget(window);
        }
    }

    _release(entries) {
        const removed = new Set(entries);
        let failure;
        for (const [window, state] of [...this._owned]) {
            if (removed.has(state.entry)) {
                try { this._hide(window); }
                catch (error) { failure = error; }
            }
        }
        if (failure) throw failure;
    }
}
