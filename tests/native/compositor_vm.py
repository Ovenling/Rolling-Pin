"""Owned virtual-GPU fixture for MangoWC on hosts without a render node."""
import gzip
import json
import lzma
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import traceback

from compositors import PROJECT, Session


GUEST = r'''
from pathlib import Path
import json, os, signal, sys, traceback
os.environ.clear()
os.environ.update(json.loads(Path('/work/env.json').read_text()))
os.environ.update(HOME='/tmp', XDG_RUNTIME_DIR='/tmp', PYTHONUNBUFFERED='1')
print('GUEST_DRI', os.listdir('/dev/dri'), flush=True)
Path('/dev/shm').mkdir(mode=0o1777, exist_ok=True)
Path('/dev/shm').chmod(0o1777)
for device in Path('/dev/dri').iterdir(): device.chmod(0o666)
owner = os.stat('/work')
os.setgroups([])
os.setgid(owner.st_gid)
os.setuid(owner.st_uid)
sys.path.insert(0, '/work/project/tests/native')
from compositors import Session, qualify
from focus import qualify_focus

class GuestSession(Session):
    def launch(self, command, tag, **kwargs):
        if tag == 'test-bus':
            config = self.root / 'test-bus.conf'
            config.write_text('<busconfig><type>session</type><listen>unix:path=' +
                str(self.root / 'test-system-bus') + '</listen><auth>EXTERNAL</auth>'
                '<policy context="default"><allow send_destination="*"/>'
                '<allow receive_sender="*"/><allow own="*"/></policy></busconfig>')
            command = [command[0], '--config-file=' + str(config), '--nofork', '--print-address=1']
        if tag in ('sway', 'mangowc'):
            env = kwargs.get('env', self.env).copy()
            for key in ('WLR_RENDERER_FORCE_SOFTWARE', 'LIBGL_ALWAYS_SOFTWARE', 'GALLIUM_DRIVER'):
                env.pop(key, None)
            env.update(WLR_RENDER_DRM_DEVICE='/dev/dri/renderD128',
                WLR_RENDERER_ALLOW_SOFTWARE='1', WLR_RENDERER='gles2',
                GBM_BACKENDS_PATH=env['ROLLING_PIN_TEST_MESA'] + '/lib/gbm')
            kwargs['env'] = env
            command = command + ['-d']
        return super().launch(command, tag, **kwargs)

result = {'compositor':'mangowc', 'status':'failed', 'checks':[]}
try:
    binaries = Path('/work/bin')
    result = qualify('mangowc', Path('/work/native'), binaries, session_class=GuestSession)
    if result['status'] == 'passed':
        focus = qualify_focus('mangowc', Path('/work/focus'), binaries, session_class=GuestSession)
        result['focus_checks'] = focus['checks']
        if focus['status'] != 'passed':
            result.update(status='failed', error=focus.get('error', 'native focus failed'))
except BaseException as error:
    result['error'] = str(error)
    traceback.print_exc()
finally:
    result['runtime'] = 'virtual-gpu-vm'
    Path('/work/result.json').write_text(json.dumps(result, indent=2) + '\n')
    print('GUEST_RESULT', json.dumps(result), flush=True)
    os.sync()
    Path('/work/finished').write_text('yes\n')
    os.sync()
    while True: signal.pause()
'''


def initramfs(report):
    """Make a small boot archive from pinned tools and queried kernel modules."""
    env = os.environ
    kernel = Path(env['ROLLING_PIN_TEST_VM_KERNEL'])
    module_root = Path(env['ROLLING_PIN_TEST_VM_MODULES'])
    files, directories = {}, {'dev', 'proc', 'sys', 'tmp', 'work', 'nix', 'nix/store', 'bin', 'modules', 'etc'}

    def add(path, destination=None):
        path = Path(path)
        name = (destination or str(path)).lstrip('/')
        files[name] = (path.read_bytes(), stat.S_IFREG | (path.stat().st_mode & 0o777))
        directories.update(str(p) for p in Path(name).parents if str(p) != '.')

    for name in ('MOUNT', 'INSMOD'):
        tool = env['ROLLING_PIN_TEST_VM_' + name]
        add(tool, '/bin/' + name.lower())
        dependencies = subprocess.run(['ldd', tool], check=True, capture_output=True, text=True).stdout
        for dependency in set(re.findall(r'/[^\s()]+', dependencies)):
            add(dependency)
    add(env['ROLLING_PIN_TEST_VM_SHELL'], '/bin/sh')
    modules = []
    for module in ('virtio_pci', 'virtio_gpu', '9pnet_virtio', '9p'):
        query = subprocess.run([env['ROLLING_PIN_TEST_VM_MODPROBE'], '--show-depends',
            '-d', str(module_root), '-S', env['ROLLING_PIN_TEST_VM_KERNEL_VERSION'], module],
            capture_output=True, text=True)
        if query.returncode:
            raise RuntimeError(f'Cannot query VM module {module}: {query.stderr}')
        for line in query.stdout.splitlines():
            if line.startswith('insmod ') and line.split()[1] not in modules:
                modules.append(line.split()[1])
    for index, source in enumerate(modules):
        data = Path(source).read_bytes()
        if source.endswith('.xz'): data = lzma.decompress(data)
        elif source.endswith('.gz'): data = gzip.decompress(data)
        elif source.endswith('.zst'):
            from compression import zstd
            data = zstd.decompress(data)
        files[f'modules/{index}.ko'] = (data, stat.S_IFREG | 0o644)
    commands = ['#!/bin/sh', 'export PATH=/bin', '/bin/mount -t proc proc /proc',
                '/bin/mount -t sysfs sysfs /sys', '/bin/mount -t devtmpfs devtmpfs /dev']
    commands += [f'/bin/insmod /modules/{i}.ko' for i in range(len(modules))]
    commands += ['/bin/mount -t 9p -o trans=virtio,version=9p2000.L,msize=1048576,ro store /nix/store',
                 '/bin/mount -t 9p -o trans=virtio,version=9p2000.L,msize=1048576 work /work',
                 'exec ' + sys.executable + ' -u /work/guest.py']
    files['init'] = (('\n'.join(commands) + '\n').encode(), stat.S_IFREG | 0o755)
    files['etc/passwd'] = ((f'root:x:0:0:root:/tmp:/bin/sh\ntest:x:{os.getuid()}:{os.getgid()}:test:/tmp:/bin/sh\n').encode(), stat.S_IFREG | 0o644)
    files['etc/group'] = ((f'root:x:0:\nusers:x:{os.getgid()}:test\n').encode(), stat.S_IFREG | 0o644)
    files['etc/machine-id'] = (b'1234567890abcdef1234567890abcdef\n', stat.S_IFREG | 0o644)
    archive = bytearray()

    def entry(name, data, mode, index):
        encoded = name.encode() + b'\0'
        fields = [index, mode, 0, 0, 2 if stat.S_ISDIR(mode) else 1, 0, len(data), 0, 0, 0, 0, len(encoded), 0]
        archive.extend(b'070701' + b''.join(f'{n:08x}'.encode() for n in fields))
        archive.extend(encoded)
        archive.extend(b'\0' * (-len(archive) % 4))
        archive.extend(data)
        archive.extend(b'\0' * (-len(archive) % 4))
    for index, directory in enumerate(sorted(directories, key=lambda p: (p.count('/'), p)), 1):
        entry(directory, b'', stat.S_IFDIR | (0o1777 if directory == 'tmp' else 0o755), index)
    for index, (name, (data, mode)) in enumerate(files.items(), len(directories) + 1):
        entry(name, data, mode, index)
    entry('TRAILER!!!', b'', 0, len(directories) + len(files) + 1)
    path = report / 'initrd'
    path.write_bytes(archive)
    (report / 'vm-inputs.json').write_text(json.dumps({
        'kernel': str(kernel), 'version': env['ROLLING_PIN_TEST_VM_KERNEL_VERSION'],
        'qemu': env['ROLLING_PIN_TEST_VM_QEMU'], 'module_root': str(module_root), 'modules': modules,
    }, indent=2) + '\n')
    return path


def qualify_mangowc_vm(report, binaries):
    result = {'compositor': 'mangowc', 'runtime': 'virtual-gpu-vm', 'status': 'failed', 'checks': []}
    report.mkdir(parents=True, exist_ok=False)
    try:
        if platform.machine() != 'x86_64' or os.getuid() == 0:
            raise RuntimeError('The MangoWC virtual-GPU fixture requires an unprivileged x86_64 host')
        if ',' in str(report): raise ValueError('The VM report path cannot contain a comma')
        work = report / 'work'
        work.mkdir()
        project = work / 'project'
        shutil.copytree(PROJECT / 'tests/native', project / 'tests/native', ignore=shutil.ignore_patterns('__pycache__'))
        for relative in ('target/native-input/native-input', 'target/debug/examples/test-logind'):
            destination = project / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(PROJECT / relative, destination)
        # This supports both Nix wrappers and development binaries; symlinks
        # into /nix/store remain usable through the read-only store export.
        shutil.copytree(binaries, work / 'bin', symlinks=True,
                        ignore=lambda directory, names: [n for n in names if n not in ('rolling-pin', 'rolling-pind', '.rolling-pin-wrapped', '.rolling-pind-wrapped')])
        library = binaries / 'librolling_pin_app.so'
        if not library.is_file():
            library = binaries.parent / 'lib/librolling_pin_app.so'
        (work / 'lib').mkdir(exist_ok=True)
        shutil.copy2(library, work / 'lib')
        keep = ('PATH', 'ROLLING_PIN_TEST_MESA',
                'ROLLING_PIN_TEST_GTK_TYPELIB_PATH', 'LOCALE_ARCHIVE', 'LANG')
        env = {name: os.environ[name] for name in keep if name in os.environ}
        env['LD_LIBRARY_PATH'] = os.environ['ROLLING_PIN_TEST_CLIENT_LIBRARIES']
        env['FONTCONFIG_FILE'] = os.environ['ROLLING_PIN_TEST_FONTCONFIG_FILE']
        (work / 'env.json').write_text(json.dumps(env))
        (work / 'guest.py').write_text(GUEST)
        archive = initramfs(report)
        with tempfile.TemporaryDirectory(prefix='rpcomp-mango-vm-') as temporary:
            session = Session(Path(temporary), report, binaries)
            try:
                session.start('sway')
                command = [os.environ['ROLLING_PIN_TEST_VM_QEMU'], '-machine', 'q35,accel=tcg',
                    '-cpu', 'max', '-smp', '2', '-m', '2048', '-nodefaults', '-no-reboot', '-nic', 'none',
                    '-vga', 'none', '-device', 'virtio-gpu-gl-pci', '-display', 'gtk,gl=on,show-menubar=off',
                    '-monitor', 'none', '-serial', 'file:' + str(report / 'serial.log'),
                    '-kernel', str(Path(os.environ['ROLLING_PIN_TEST_VM_KERNEL']) / 'bzImage'),
                    '-initrd', str(archive), '-append', 'console=ttyS0 panic=-1 loglevel=5',
                    '-virtfs', 'local,path=/nix/store,mount_tag=store,security_model=none,readonly=on',
                    '-virtfs', 'local,path=' + str(work) + ',mount_tag=work,security_model=none']
                (report / 'qemu-command.json').write_text(json.dumps(command, indent=2) + '\n')
                process = session.launch(command, 'qemu', env=session.env | {'GDK_BACKEND': 'wayland'})
                session.critical.append(process)
                session.wait(lambda: (work / 'finished').exists(), 'MangoWC guest did not finish', timeout=240)
                result = json.loads((work / 'result.json').read_text())
                session.screenshot('virtual-gpu')
            finally:
                session.close()
    except Exception as error:
        result.update(status='failed', error=str(error))
        (report / 'failure.txt').write_text(traceback.format_exc())
    (report / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    return result
