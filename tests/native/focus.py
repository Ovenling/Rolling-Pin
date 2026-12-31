#!/usr/bin/env python3
"""Check native focus ownership in an owned compositor and private buses."""
import argparse
import json
from pathlib import Path
import re
import tempfile
import traceback

from compositors import COMPOSITORS, PROJECT, Session
from standalone import png


def qualify_focus(name, report, binaries, session_class=Session):
    result = {'compositor': name, 'status': 'failed', 'checks': []}
    report.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix='rpcomp-') as temporary:
        session = session_class(Path(temporary), report, binaries)
        try:
            session.start(name)
            env = session.env | {
                'GDK_BACKEND': 'wayland', 'GSK_RENDERER': 'cairo',
                'GI_TYPELIB_PATH': session.env['ROLLING_PIN_TEST_GTK_TYPELIB_PATH'] + ':' + session.env.get('GI_TYPELIB_PATH', ''),
            }
            receiver = session.launch(['gjs', '-m', str(PROJECT / 'tests/native/gnome-receiver.js'),
                                       str(session.root / 'unused.png'), '--idle'], 'focus-receiver', env=env)
            def receiver_active():
                assert receiver.poll() is None, (report / 'focus-receiver.log').read_text()
                events = [line for line in (report / 'focus-receiver.log').read_text().splitlines()
                          if line.startswith('Native receiver focus changed:')]
                return bool(events) and events[-1].endswith('true')
            session.wait(receiver_active, 'native receiver did not gain keyboard focus')
            # Give the receiver actual pointer/keyboard activity before mapping
            # a pin, rather than relying solely on its automatic activation.
            session.point('move', 150, 400)
            session.point('click', 150, 400)
            session.input('key 30 0')
            session.wait(lambda: 'Native receiver key pressed: 97' in (report / 'focus-receiver.log').read_text(),
                         'native receiver did not receive initial A key')
            daemon = session.launch([str(binaries / 'rolling-pind')], 'daemon',
                                    env=session.env | {'WAYLAND_DEBUG': 'client'})
            def daemon_ready():
                assert daemon.poll() is None, (report / 'daemon.log').read_text()[-1500:]
                return session.run([str(binaries / 'rolling-pin'), '--json', 'status']).returncode == 0
            session.wait(daemon_ready, 'daemon not ready')
            image = session.root / 'pin.png'
            image.write_bytes(png(160, 100))
            session.cli(str(image), '--x', '260', '--y', '190')
            session.wait(session.bounds, 'pin did not render')
            initial = session.bounds()
            trace = (report / 'daemon.log').read_text()
            roots, children = trace.count('.get_layer_surface('), trace.count('.get_subsurface(')
            session.run(['wayland-info'], check=True)
            initial_keys = (report / 'focus-receiver.log').read_text().count('Native receiver key pressed: 97')
            session.input('key 30 0')  # Ordinary input must stay with the receiver.
            assert receiver_active(), 'pin startup stole keyboard focus from a native window'
            session.wait(lambda: (report / 'focus-receiver.log').read_text().count('Native receiver key pressed: 97') > initial_keys,
                         'pin startup diverted ordinary keyboard input')
            result['checks'].append('startup_preserves_native_receiver_focus')
            trace_offset = len((report / 'daemon.log').read_text())
            session.point('move', 338, 240)
            session.point('move', 340, 240)
            session.point('click', 340, 240)
            session.wait(lambda: not receiver_active(), 'pin click did not acquire keyboard focus')
            surfaces = re.findall(r'\.get_layer_surface\([^\n]*?(wl_surface@\d+)', trace)
            assert surfaces, 'pin layer root missing from trace'
            session.wait(lambda: any(re.search(r'wl_keyboard@\d+\.enter[^\n]*' + re.escape(surface) + r'\b',
                                              (report / 'daemon.log').read_text()[trace_offset:])
                                     for surface in surfaces), 'pin root did not receive keyboard enter')
            sample = (220 * 800 + 320) * 3  # Away from the nested cursor.
            before = session.pixels()[sample:sample + 3]
            session.input('scroll 15')
            session.wait(lambda: session.pixels()[sample:sample + 3] != before, 'pin opacity did not change')
            session.input('key 11 0')
            session.wait(lambda: session.pixels()[sample:sample + 3] == before, 'focused pin did not receive reset key')
            result['checks'].append('pin_click_acquires_keyboard_focus')
            session.point('move', 150, 400)
            session.point('click', 150, 400)
            session.wait(receiver_active, 'pin prevented focus returning to the native window')
            session.input('key 48 0')
            session.wait(lambda: 'Native receiver key pressed: 98' in (report / 'focus-receiver.log').read_text(),
                         'native receiver did not receive B after outside click')
            session.wait(lambda: session.bounds() == initial, 'focus return changed pin presentation')
            trace = (report / 'daemon.log').read_text()
            assert roots > 0 and children > 0
            assert trace.count('.get_layer_surface(') == roots and trace.count('.get_subsurface(') == children, 'focus return replaced shared surfaces'
            result['checks'].append('outside_click_restores_native_receiver_focus')
            session.screenshot('after-focus-cycle')
            session.cli('quit')
            daemon.wait(timeout=5)
            assert daemon.returncode == 0
            result['status'] = 'passed'
        except Exception as error:
            result['error'] = str(error)
            (report / 'failure.txt').write_text(traceback.format_exc())
            if hasattr(session, 'parent_env'):
                try: session.screenshot('failure')
                except Exception: pass
        finally:
            session.close()
            (report / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--compositor', choices=tuple(c for c in COMPOSITORS if c != 'gnome'), nargs='+', required=True)
    parser.add_argument('--bin-dir', default='target/debug')
    parser.add_argument('--output', required=True)
    args = parser.parse_args()
    report, binaries = Path(args.output).resolve(), Path(args.bin_dir).resolve()
    report.mkdir(parents=True, exist_ok=False)
    results = []
    for name in args.compositor:
        if name == 'mangowc':
            from compositor_vm import qualify_mangowc_vm
            result = qualify_mangowc_vm(report / name, binaries)
        else:
            result = qualify_focus(name, report / name, binaries)
        results.append(result)
        print(json.dumps(result), flush=True)
    (report / 'results.json').write_text(json.dumps(results, indent=2) + '\n')
    raise SystemExit(0 if all(r['status'] == 'passed' for r in results) else 1)


if __name__ == '__main__': main()
