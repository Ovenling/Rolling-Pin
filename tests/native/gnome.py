#!/usr/bin/env python3
"""Native GNOME/extension tests; only owned headless Shell and private buses."""
import argparse
import json
from pathlib import Path
import shutil
import struct
import tempfile
import time
import traceback
import zlib

from compositors import PROJECT, Session, WIDTH, HEIGHT, qualify
from standalone import png
from pin_menu import menu_background, action_y, menu_position


def rgb_png(data):
    """Decode screenshot RGB/RGBA8 rows, including PNG's five filter types."""
    offset, compressed, header = 8, bytearray(), None
    while offset < len(data):
        size = struct.unpack('!I', data[offset:offset + 4])[0]
        kind, value = data[offset + 4:offset + 8], data[offset + 8:offset + 8 + size]
        if kind == b'IHDR': header = struct.unpack('!2I5B', value)
        if kind == b'IDAT': compressed.extend(value)
        offset += size + 12
    width, height, depth, color, compression, filtering, interlace = header
    assert depth == 8 and color in (2, 6) and not interlace, header
    channels, raw = (3 if color == 2 else 4), zlib.decompress(compressed)
    stride = width * channels
    previous, result, offset = bytearray(stride), bytearray(), 0
    for _ in range(height):
        method, row = raw[offset], bytearray(raw[offset + 1:offset + stride + 1])
        offset += stride + 1
        if method:
            for index in range(stride):
                left = row[index - channels] if index >= channels else 0
                above = previous[index]
                corner = previous[index - channels] if index >= channels else 0
                if method == 1: predict = left
                elif method == 2: predict = above
                elif method == 3: predict = (left + above) // 2
                else:
                    assert method == 4
                    guess = left + above - corner
                    choices = (abs(guess - left), abs(guess - above), abs(guess - corner))
                    predict = (left, above, corner)[choices.index(min(choices))]
                row[index] = (row[index] + predict) & 255
        if channels == 3: result.extend(row)
        else:
            for index in range(0, stride, 4): result.extend(row[index:index + 3])
        previous = row
    return width, height, bytes(result)


class GnomeSession(Session):
    root_request = '.get_toplevel('
    monitor_size = '800x600'
    extension_directory = PROJECT / 'gnome/extension'
    def launch(self, command, tag, **kwargs):
        if tag == 'gnome-shell':
            # Client and Shell must see the same real PID for peer authentication.
            # The private /dev and read-only filesystem sandbox are retained.
            command = [word for word in command if word != '--unshare-pid']
            command = ['--virtual-monitor=' + self.monitor_size if word.startswith('--virtual-monitor=')
                       else word for word in command]
            command.append('--unsafe-mode')  # Owned test Shell only, for input/screenshot RPC.
        return super().launch(command, tag, **kwargs)

    def eval(self, source):
        source = '(async()=>(' + source + '))()'
        result = self.run(['gjs', '-m', str(PROJECT / 'tests/native/gnome-control.js'), 'eval', source])
        assert result.returncode == 0, result.stderr.decode()
        return json.loads(result.stdout)

    def start(self, name='gnome', extension=True):
        if extension:
            destination = self.root / 'data/gnome-shell/extensions/ing.ovenl.rolling_pin'
            shutil.copytree(self.extension_directory, destination)
        (self.root / 'background.ppm').write_bytes(b'P6\n1 1\n255\n' + bytes((40, 80, 120)))
        super().start('gnome')
        self.parent_env = self.env.copy()  # Enables generic failure screenshots.
        def ready():
            result = self.run(['gjs', '-m', str(PROJECT / 'tests/native/gnome-control.js'), 'eval', 'true'])
            return result.returncode == 0
        self.wait(ready, 'private GNOME Shell D-Bus service missing', timeout=30)
        if extension:
            # The memory settings backend is per process. Enable through the
            # owned Shell manager, not a separate CLI's GSettings instance.
            self.eval("(await import('resource:///org/gnome/shell/ui/main.js')).extensionManager.enableExtension('ing.ovenl.rolling_pin')")
            self.wait(lambda: self.eval("(await import('resource:///org/gnome/shell/ui/main.js')).extensionManager.lookup('ing.ovenl.rolling_pin')?.state === 1"),
                      'private extension did not enable')
        self.eval("""(async () => {
            const {default: Clutter} = await import('gi://Clutter');
            const Main = await import('resource:///org/gnome/shell/ui/main.js');
            new Gio.Settings({schema_id:'org.gnome.desktop.interface'}).set_boolean('enable-hot-corners', false);
            const background = new Gio.Settings({schema_id:'org.gnome.desktop.background'});
            for (const key of ['picture-uri', 'picture-uri-dark'])
                background.set_string(key, 'file://' + GLib.getenv('HOME') + '/background.ppm');
            Main.overview.hide();
            const seat = global.stage.get_context().get_backend().get_default_seat();
            global._rpPointer = seat.create_virtual_device(Clutter.InputDeviceType.POINTER_DEVICE);
            global._rpKeyboard = seat.create_virtual_device(Clutter.InputDeviceType.KEYBOARD_DEVICE);
            global._rpPointer.notify_absolute_motion(GLib.get_monotonic_time(), 700, 500);
            return true;
        })()""")
        self.wait(lambda: self.eval("!(await import('resource:///org/gnome/shell/ui/main.js')).overview.visible"), 'private overview did not close')

    def screenshot(self, name):
        path = self.root / 'screenshot.png'
        path.unlink(missing_ok=True)
        self.run(['gjs', '-m', str(PROJECT / 'tests/native/gnome-control.js'), 'screenshot', str(path)], check=True)
        shutil.copyfile(path, self.report / (name + '.png'))
        if name != 'latest':
            windows = self.eval("global.display.list_all_windows().map(w=>{const r=w.get_frame_rect();return {pid:w.get_pid(),title:w.get_title(),app:w.get_wm_class(),x:r.x,y:r.y,width:r.width,height:r.height,native:w.get_client_type()===Meta.WindowClientType.WAYLAND,above:w.is_above(),sticky:w.is_on_all_workspaces(),type:w.get_window_type()};})")
            (self.report / (name + '-windows.json')).write_text(json.dumps(windows, indent=2))

    def clipboard(self):
        # GNOME deliberately has no data-control. A real focused native
        # receiver must consume its core Wayland clipboard offer.
        env = self.env.copy()
        env['GI_TYPELIB_PATH'] = env['ROLLING_PIN_TEST_GTK_TYPELIB_PATH'] + ':' + env.get('GI_TYPELIB_PATH', '')
        env['GDK_BACKEND'] = 'wayland'
        env['GSK_RENDERER'] = 'cairo'
        destination = self.root / 'received.png'
        process = self.launch(['gjs', '-m', str(PROJECT / 'tests/native/gnome-receiver.js'), str(destination)],
                              'clipboard-receiver', env=env)
        self.wait(lambda: self.eval(f'global.display.list_all_windows().some(w=>w.get_pid()==={process.pid} && w.get_frame_rect().width > 0)'),
                  'native clipboard receiver did not map')
        self.screenshot('clipboard-receiver')
        # New background applications cannot always activate themselves. Click
        # its exposed client area just as a user would before requesting paste.
        self.point('click', 150, 400)
        process.wait(timeout=15)
        assert process.returncode == 0, (self.report / 'clipboard-receiver.log').read_text()
        return destination.read_bytes()

    def extension(self, expression):
        return self.eval("(async()=>{const e=(await import('resource:///org/gnome/shell/ui/main.js'))"
                         ".extensionManager.lookup('ing.ovenl.rolling_pin').stateObj;return (" + expression + ");})()")

    def start_daemon(self, tag='daemon'):
        process = self.launch([str(self.binaries / 'rolling-pind')], tag,
                              env=self.env | {'WAYLAND_DEBUG': 'client'})
        def ready():
            assert process.poll() is None, (self.report / (tag + '.log')).read_text()[-2000:]
            result = self.run([str(self.binaries / 'rolling-pin'), '--json', 'status'])
            return result.returncode == 0
        self.wait(ready, 'native daemon not ready')
        return process

    def change_scale(self, scale):
        # Mutter 50's documented DisplayConfig API, only on the owned bus.
        return self.eval("""(async()=>{
            const call=(method,args)=>new Promise((resolve,reject)=>Gio.DBus.session.call(
                'org.gnome.Mutter.DisplayConfig','/org/gnome/Mutter/DisplayConfig',
                'org.gnome.Mutter.DisplayConfig',method,args,null,0,3000,null,
                (bus,result)=>{try{resolve(bus.call_finish(result).deep_unpack());}catch(e){reject(e);}}));
            const [serial,monitors]=await call('GetCurrentState',null);
            const monitor=monitors[0],mode=monitor[1].find(m=>m[6]['is-current']?.get_boolean());
            if (!mode[5].includes(SCALE)) throw new Error('Requested scale unavailable: '+mode[5]);
            await call('ApplyMonitorsConfig',new GLib.Variant('(uua(iiduba(ssa{sv}))a{sv})',
                [serial,1,[[0,0,SCALE,0,true,[[monitor[0][0],mode[0],{}]]]],{}]));
            return true;
        })()""".replace('SCALE', str(float(scale))))

    def pixels(self):
        self.screenshot('latest')
        width, height, pixels = rgb_png((self.root / 'screenshot.png').read_bytes())
        assert (width, height) == (WIDTH, HEIGHT), (width, height)
        return pixels

    def input(self, text):
        words = text.split()
        prefix = "const {default:C}=await import('gi://Clutter');const t=GLib.get_monotonic_time();"
        action = words[0]
        if action in ('move', 'click', 'rightclick'):
            x, y = map(int, words[1:3])
            code = f'global._rpPointer.notify_absolute_motion(t,{x},{y});'
            if action != 'move':
                button = 1 if action == 'click' else 3
                code += f'global._rpPointer.notify_button(t,{button},C.ButtonState.PRESSED);'
                code += f'global._rpPointer.notify_button(t+1000,{button},C.ButtonState.RELEASED);'
        elif action == 'button':
            code = f'global._rpPointer.notify_button(t,1,C.ButtonState.{"PRESSED" if int(words[1]) else "RELEASED"});'
        elif action == 'scroll':
            direction = 'UP' if int(words[1]) < 0 else 'DOWN'
            code = f'global._rpPointer.notify_discrete_scroll(t,C.ScrollDirection.{direction},C.ScrollSource.WHEEL);'
        elif action in ('down', 'up'):
            code = f'global._rpKeyboard.notify_key(t,{int(words[1])},C.KeyState.{"PRESSED" if action == "down" else "RELEASED"});'
        elif action == 'key':
            code = f'global._rpKeyboard.notify_key(t,{int(words[1])},C.KeyState.PRESSED);global._rpKeyboard.notify_key(t+1000,{int(words[1])},C.KeyState.RELEASED);'
        else: raise ValueError(text)
        self.eval('(async()=>{' + prefix + code + 'return true;})()')
        time.sleep(0.12)
        with (self.report / 'input-positions.jsonl').open('a') as log:
            log.write(json.dumps({'command': text, 'pointer': self.eval('global.get_pointer()')}) + '\n')


def extra_case(name, report, binaries):
    result = {'case': name, 'status': 'failed', 'checks': []}
    report.mkdir()
    with tempfile.TemporaryDirectory(prefix='rpcomp-') as temporary:
        session = GnomeSession(Path(temporary), report, binaries)
        if name == 'topology': session.monitor_size = '1600x1200'
        try:
            session.start(extension=name != 'missing-extension')
            if name == 'missing-extension':
                daemon = session.launch([str(binaries / 'rolling-pind')], 'daemon')
                daemon.wait(timeout=5)
                error = (report / 'daemon.log').read_text()
                assert daemon.returncode != 0 and 'enable the Rolling Pin GNOME Shell extension' in error, error
                assert not (session.root / 'ing.ovenl.rolling_pin/control.sock').exists()
                result['checks'].append('missing_extension_actionable_no_socket')
            else:
                if name == 'lifecycle':
                    env = session.env | {'GDK_BACKEND': 'wayland', 'GSK_RENDERER': 'cairo',
                        'GI_TYPELIB_PATH': session.env['ROLLING_PIN_TEST_GTK_TYPELIB_PATH'] + ':' + session.env.get('GI_TYPELIB_PATH', '')}
                    receiver = session.launch(['gjs', '-m', str(PROJECT / 'tests/native/gnome-receiver.js'),
                                               str(session.root / 'unused.png'), '--idle'], 'background-window', env=env)
                    session.wait(lambda: session.eval(f'global.display.list_all_windows().some(w=>w.get_pid()==={receiver.pid}&&w.get_frame_rect().width>0)'), 'background native window missing')
                    session.point('click', 150, 400)
                    session.wait(lambda: session.eval(f'global.display.focus_window?.get_pid()==={receiver.pid}'), 'background native window not focused')
                daemon = session.start_daemon()
                image = session.root / 'pin.png'
                image.write_bytes(png(160, 100))
                session.cli(str(image), '--x', '260', '--y', '190')
                if name == 'lifecycle':
                    session.wait(session.bounds, 'pin missing before lock')
                    original = session.bounds()
                    assert session.eval(f'global.display.focus_window?.get_pid()==={receiver.pid}'), 'pin startup stole keyboard focus'
                    session.point('click', 150, 400)
                    assert session.bounds() == original, 'focused background window obscured the pin'
                    assert session.eval(f'global.display.list_all_windows().some(w=>w.get_pid()==={receiver.pid}&&w.get_window_type()===Meta.WindowType.NORMAL&&!w.is_above())')
                    session.screenshot('above-normal-window')
                    result['checks'].append('native_above_normal_window_without_startup_focus_theft')
                    # Exercise Shell's actual mode update and extension manager,
                    # independently of the separate logind visibility fixture.
                    session.eval("(await import('resource:///org/gnome/shell/ui/main.js')).sessionMode.pushMode('unlock-dialog')")
                    session.wait(lambda: session.bounds() is None, 'Shell lock mode left pins visible')
                    assert session.extension('e._bridge !== null && e._locked && e._owned.size === 1')
                    assert session.extension('e._focus([...e._owned.values()][0].entry,global.get_current_time()) === false')
                    assert daemon.poll() is None
                    session.eval("(await import('resource:///org/gnome/shell/ui/main.js')).sessionMode.popMode('unlock-dialog')")
                    session.wait(lambda: session.bounds() == original, 'unlock did not restore native pins')
                    result['checks'].append('shell_lock_mode_keeps_bridge_denies_focus_restores_mapping')
                    session.cli('hide')
                    session.eval("(await import('resource:///org/gnome/shell/ui/main.js')).sessionMode.pushMode('unlock-dialog')")
                    session.eval("(await import('resource:///org/gnome/shell/ui/main.js')).sessionMode.popMode('unlock-dialog')")
                    assert session.bounds() is None, 'unlock overrode manual hide'
                    session.cli('show')
                    session.wait(session.bounds, 'show did not restore after unlock')
                    result['checks'].append('fast_lock_unlock_preserves_manual_hide')
                    session.eval("(await import('resource:///org/gnome/shell/ui/main.js')).extensionManager.disableExtension('ing.ovenl.rolling_pin')")
                    assert session.bounds() is None, 'disabled extension left pin pixels visible'
                    daemon.wait(timeout=3)
                    assert daemon.returncode != 0
                    assert not (session.root / 'ing.ovenl.rolling_pin/control.sock').exists()
                    result['checks'].append('extension_disable_hides_and_daemon_fails_closed')
                    session.eval("(await import('resource:///org/gnome/shell/ui/main.js')).extensionManager.enableExtension('ing.ovenl.rolling_pin')")
                    session.wait(lambda: session.extension('e._bridge !== null'), 'extension did not restart')
                    session.start_daemon('restarted-daemon')
                    session.cli(str(image), '--x', '260', '--y', '190')
                    session.wait(session.bounds, 'fresh daemon failed after extension restart')
                    session.cli('quit')
                    result['checks'].append('fresh_daemon_after_extension_restart')
                elif name == 'menu-readiness':
                    session.wait(session.bounds, 'pin missing before pending menu')
                    session.extension("(()=>{e._savedPlace=e._place.bind(e);e._gate=true;e._delayed=0;"
                                      "e._place=entry=>{const ready=e._savedPlace(entry);if(entry.desired.menu&&e._gate){e._delayed++;return false;}return ready;};return true;})()")
                    menu_x, menu_y = menu_position(340, 240, WIDTH, HEIGHT)
                    session.point('rightclick', 340, 240)
                    session.wait(lambda: session.extension('e._delayed >= 3'), 'menu placement was not polled')
                    for x in (350, 355, 360):
                        session.point('move', x, 250)
                        assert daemon.poll() is None, 'pending menu redraw stopped the daemon'
                    session.extension('(e._gate=false,true)')
                    def menu_visible():
                        pixel = session.pixels()[((menu_y + 58) * WIDTH + menu_x + 190) * 3:][:3]
                        return menu_background(pixel)
                    session.wait(menu_visible, 'pending menu did not become visible')
                    session.point('click', menu_x + 20, menu_y + action_y('save', HEIGHT))
                    session.wait(lambda: list((session.root / 'Pictures/saved').glob('*.png')), 'ready menu did not accept Save')
                    session.cli('quit')
                    result['checks'].append('pending_menu_pointer_redraw_preserves_placeholder_and_presents_after_ready')
                else:
                    session.screenshot('before-scale')
                    trace = (report / 'daemon.log').read_text()
                    roots, children = trace.count('.get_toplevel('), trace.count('.get_subsurface(')
                    session.extension("(()=>{e._savedPlace=e._place.bind(e);e._gate=true;e._delayed=0;"
                                      "e._place=entry=>{if(entry.desired.width===800&&e._gate){e._delayed++;return false;}return e._savedPlace(entry);};return true;})()")
                    session.change_scale(2)
                    session.wait(lambda: session.extension('e._delayed >= 3'), 'changed geometry was not repolled', timeout=5)
                    session.screenshot('placement-pending')
                    _, _, pixels = rgb_png((report / 'placement-pending.png').read_bytes())
                    assert not any(pixels[i:i+3] == bytes((220,30,40)) for i in range(0,len(pixels),3)), 'unpositioned root still presented images'
                    session.extension('(e._gate=false,true)')
                    session.wait(lambda: session.extension("[...e._owned.keys()].some(w=>w.get_frame_rect().width===800&&w.get_frame_rect().height===600)"), 'scaled root not positioned')
                    session.screenshot('after-scale')
                    _, _, pixels = rgb_png((report / 'after-scale.png').read_bytes())
                    assert any(pixels[i:i+3] == bytes((220,30,40)) for i in range(0,len(pixels),3)), 'positioned root did not restore images'
                    trace = (report / 'daemon.log').read_text()
                    assert roots > 0 and children > 0
                    assert trace.count('.get_toplevel(') == roots and trace.count('.get_subsurface(') == children, 'scaling replaced shared roots or image subsurfaces'
                    result['checks'].append('output_scale_change_hides_repolls_and_restores_shared_root')
                    session.cli('quit')
            result['status'] = 'passed'
        except Exception as error:
            result['error'] = str(error)
            (report / 'failure.txt').write_text(traceback.format_exc())
            try: session.screenshot('failure')
            except Exception: pass
        finally:
            session.close()
            (report / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bin-dir', default='target/debug')
    parser.add_argument('--output', required=True)
    parser.add_argument('--extension-dir', default=str(GnomeSession.extension_directory))
    parser.add_argument('--case', choices=('native', 'missing-extension', 'lifecycle', 'topology', 'menu-readiness'), nargs='+',
                        default=['native', 'missing-extension', 'lifecycle', 'topology', 'menu-readiness'])
    args = parser.parse_args()
    GnomeSession.extension_directory = Path(args.extension_dir).resolve()
    report, binaries = Path(args.output).resolve(), Path(args.bin_dir).resolve()
    report.mkdir(parents=True, exist_ok=False)
    results = []
    for name in args.case:
        result = (qualify('gnome', report / name, binaries, session_class=GnomeSession, native_gnome=True)
                  if name == 'native' else extra_case(name, report / name, binaries))
        shell_log = report / name / 'gnome-shell.log'
        if result['status'] == 'passed' and 'meta_window_set_stack_position_no_sync' in shell_log.read_text():
            result.update(status='failed', error='GNOME policy raised an unstacked native window')
            (report / name / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
        results.append(result)
        print(json.dumps(result), flush=True)
    (report / 'results.json').write_text(json.dumps(results, indent=2) + '\n')
    raise SystemExit(0 if all(result['status'] == 'passed' for result in results) else 1)


if __name__ == '__main__': main()
