#!/usr/bin/env python
"""Build an isolated diagnostic snapshot and run ONLY the hidden smoke mode."""
import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import time
import zipfile

REPO = Path(__file__).resolve().parents[3]
SCRATCH = Path(os.environ.get('LOCALAPPDATA', '')) / 'hermes' / 'cache' / 'scratch'
TARGET = 'x86_64-pc-windows-msvc'


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def pe_imports(path):
    """Read direct and delay-load PE imports; dynamic loads are NOT enumerated."""
    data = path.read_bytes()
    def unpack(fmt, pos):
        return struct.unpack_from(fmt, data, pos)
    if data[:2] != b'MZ':
        raise ValueError('not a PE file')
    pe = unpack('<I', 0x3c)[0]
    if data[pe:pe + 4] != b'PE\0\0':
        raise ValueError('bad PE signature')
    machine, nsections, _, _, _, optsize, _ = unpack('<HHIIIHH', pe + 4)
    opt = pe + 24
    magic = unpack('<H', opt)[0]
    if magic not in (0x10b, 0x20b):
        raise ValueError('unknown PE optional header')
    directory = opt + (112 if magic == 0x20b else 96)
    sections = []
    for i in range(nsections):
        s = opt + optsize + i * 40
        vsize, va, rawsize, raw = unpack('<IIII', s + 8)
        sections.append((va, max(vsize, rawsize), raw, rawsize))
    def offset(rva):
        for va, size, raw, rawsize in sections:
            if va <= rva < va + size and rva - va < rawsize:
                return raw + rva - va
        raise ValueError(f'RVA not in file-backed section: {rva:#x}')
    def string(rva):
        start = offset(rva)
        end = data.find(b'\0', start)
        if end < 0:
            raise ValueError('unterminated PE string')
        return data[start:end].decode('ascii')
    def read_table(index, record_fmt, name_field, delay=False):
        rva, size = unpack('<II', directory + index * 8)
        if not rva or not size:
            return []
        pos, step, result = offset(rva), struct.calcsize(record_fmt), []
        for _ in range(min(size // step + 1, 4096)):
            record = unpack(record_fmt, pos)
            if not any(record):
                return result
            if delay and not (record[0] & 1):
                raise ValueError('delay-import table uses unsupported VA form')
            result.append(string(record[name_field]))
            pos += step
        raise ValueError('unterminated import table')
    return {'machine': hex(machine), 'imports': read_table(1, '<IIIII', 3),
            'delay_imports': read_table(13, '<IIIIIIII', 1, True)}


def observed_modules(pid):
    """Best-effort sample of this child process, not a complete dependency trace."""
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    psapi = ctypes.WinDLL('psapi', use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    psapi.EnumProcessModulesEx.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.HMODULE), wintypes.DWORD, ctypes.POINTER(wintypes.DWORD), wintypes.DWORD]
    psapi.GetModuleFileNameExW.argtypes = [wintypes.HANDLE, wintypes.HMODULE, wintypes.LPWSTR, wintypes.DWORD]
    h = kernel.OpenProcess(0x0400 | 0x0010, False, pid)
    if not h:
        return []
    try:
        arr = (wintypes.HMODULE * 2048)()
        needed = wintypes.DWORD()
        if not psapi.EnumProcessModulesEx(h, arr, ctypes.sizeof(arr), ctypes.byref(needed), 3):
            return []
        result = []
        for mod in arr[:min(needed.value // ctypes.sizeof(wintypes.HMODULE), len(arr))]:
            name = ctypes.create_unicode_buffer(32768)
            if psapi.GetModuleFileNameExW(h, mod, name, len(name)):
                result.append(name.value)
        return result
    finally:
        kernel.CloseHandle(h)


def run_capture(command, cwd, env, log, timeout):
    with log.open('w', encoding='utf-8', errors='replace') as f:
        f.write('COMMAND: ' + subprocess.list2cmdline([str(c) for c in command]) + '\n')
        f.flush()
        p = subprocess.run([str(c) for c in command], cwd=cwd, env=env,
                           stdout=f, stderr=subprocess.STDOUT, timeout=timeout)
    if p.returncode:
        raise RuntimeError(f'command exited {p.returncode}; see {log}')


def smoke(exe, working_directory, env, timeout, log=None):
    log = log or working_directory / 'smoke.log'
    seen = set()
    timed_out = False
    with log.open('wb') as f:
        p = subprocess.Popen([str(exe), '--smoke-test'], cwd=working_directory, env=env, stdout=f, stderr=subprocess.STDOUT)
        end = time.monotonic() + timeout
        while p.poll() is None:
            seen.update(observed_modules(p.pid))
            if time.monotonic() >= end:
                p.kill()
                timed_out = True
                break
            time.sleep(0.05)
        code = p.wait()
    return {'exit_code': code, 'timed_out': timed_out, 'sampled_module_paths': sorted(seen, key=str.lower),
            'log': str(log), 'working_directory': str(working_directory),
            'note': 'Sampled modules can miss short-lived loads; this is not a complete dependency trace.'}


SMOKE_MARKER = 'native-winui-smoke: all four synthetic provider labels'
PAYLOAD = ('quotra-widget.exe', 'assets/Quotra.ico')


def require_smoke_success(result, log):
    result['success_marker_present'] = SMOKE_MARKER in log.read_text(encoding='utf-8', errors='replace')
    if result['exit_code'] or result['timed_out'] or not result['success_marker_present']:
        raise RuntimeError(f'smoke failed or success marker absent; see {log}')


def relocated_smoke(stage, root, env, report):
    """Round-trip the diagnostic payload, then smoke from an unrelated CWD.

    This deliberately does not claim to exercise the tray or icon loader.
    Only known payload entries are extracted; never extract an arbitrary archive.
    """
    payload_zip = root / 'relocation-payload.zip'
    relocated = root / 'relocated-payload'
    cwd = root / 'relocation-working-directory'
    relocated.mkdir()
    cwd.mkdir()
    result: dict = {'status': 'incomplete', 'payload_archive': str(payload_zip),
              'executable_directory': str(relocated), 'working_directory': str(cwd),
              'note': 'Hidden smoke does not load the icon, enable tray/hotkey, or prove clean-machine portability.'}
    report['relocation'] = result
    with zipfile.ZipFile(payload_zip, 'w', compression=zipfile.ZIP_DEFLATED) as archive:
        for name in PAYLOAD:
            archive.write(stage / name, name)
    with zipfile.ZipFile(payload_zip) as archive:
        if archive.namelist() != list(PAYLOAD) or archive.testzip() is not None:
            raise RuntimeError('relocation payload ZIP failed verification')
        for name in PAYLOAD:
            destination = relocated / name
            destination.parent.mkdir(parents=True, exist_ok=True)
            with archive.open(name) as source, destination.open('wb') as target:
                shutil.copyfileobj(source, target)
    result['payload_sha256'] = {name: digest(relocated / name) for name in PAYLOAD}
    if any(result['payload_sha256'][name] != digest(stage / name) for name in PAYLOAD):
        raise RuntimeError('relocated payload differs from staged files')
    log = stage / 'relocated-smoke.log'
    result['smoke'] = smoke(relocated / PAYLOAD[0], cwd, env, 60, log)
    require_smoke_success(result['smoke'], log)
    result['status'] = 'smoke_passed'


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--name', default=None, help='new scratch subdirectory name; default uses timestamp and PID')
    locks = p.add_mutually_exclusive_group()
    locks.add_argument('--refresh-snapshot-lock', action='store_true', help='regenerate ONLY the scratch snapshot lockfile offline before --locked build')
    locks.add_argument('--lockfile', type=Path, help='use an existing lockfile in the scratch snapshot only')
    p.add_argument('--timeout', type=int, default=600, help='build timeout seconds; smoke is limited to 60 seconds')
    args = p.parse_args()
    if os.name != 'nt':
        raise SystemExit('Windows is required')
    name = args.name or f'quotra-widget-stage-{time.strftime("%Y%m%d-%H%M%S")}-{os.getpid()}'
    if not name or name in ('.', '..') or Path(name).name != name or any(c in name for c in '/\\:'):
        raise SystemExit('--name must be a single new directory name')
    root = SCRATCH / name
    root.mkdir(parents=True, exist_ok=False)
    snapshot, stage, target = root / 'snapshot', root / 'stage', root / 'target'
    stage.mkdir()
    print('Scratch root:', root, flush=True)
    report = {'status': 'incomplete', 'repo': str(REPO), 'scratch_root': str(root),
              'target': TARGET, 'lock_refreshed_in_snapshot': args.refresh_snapshot_lock}
    manifest = snapshot / 'rust' / 'crates' / 'quotra-widget' / 'Cargo.toml'
    try:
        # A snapshot avoids touching another worker's files or the live Cargo.lock.
        shutil.copytree(REPO / 'rust' / 'crates', snapshot / 'rust' / 'crates',
                        ignore=shutil.ignore_patterns('target', '.git'))
        catalog = snapshot / 'src' / 'Quotra.WinUI' / 'Data' / 'providers.json'
        catalog.parent.mkdir(parents=True)
        shutil.copy2(REPO / 'src' / 'Quotra.WinUI' / 'Data' / 'providers.json', catalog)
        # The widget resolves its icon relative to the staged executable. The
        # snapshot does not need an icon; the stage gets the actual ICO below.
        icon = REPO / 'src' / 'Quotra.WinUI' / 'Assets' / 'Quotra.ico'
        assets = stage / 'assets'
        assets.mkdir()
        shutil.copy2(icon, assets / 'Quotra.ico')
        source_files = sorted(f for f in snapshot.rglob('*') if f.is_file())
        report['snapshot_files'] = {str(f.relative_to(snapshot)): digest(f) for f in source_files}
        source_lock = manifest.parent / 'Cargo.lock'
        report['source_lock_sha256'] = digest(source_lock) if source_lock.is_file() else None
        if not source_lock.is_file() and not (args.lockfile or args.refresh_snapshot_lock):
            raise RuntimeError('snapshot has no Cargo.lock; supply --lockfile or explicitly use --refresh-snapshot-lock')
        report['staged_icon_sha256'] = digest(assets / 'Quotra.ico')
        report['snapshot_source_icon_path'] = str(snapshot / 'src' / 'Quotra.WinUI' / 'Assets' / 'Quotra.ico')
        report['snapshot_source_icon_exists'] = Path(report['snapshot_source_icon_path']).exists()
        report['staged_icon_relative_to_executable'] = 'assets/Quotra.ico'
        report['icon_note'] = ('Icon is resolved beside the executable for desktop shell; '
                               'the hidden smoke does not load the icon or register a tray.')
        buildenv = os.environ.copy()
        temp = root / 'tmp'
        temp.mkdir()
        buildenv.update({'CARGO_TARGET_DIR': str(target), 'CARGO_NET_OFFLINE': 'true',
                         'TEMP': str(temp), 'TMP': str(temp), 'TMPDIR': str(temp)})
        run_capture(['rustc', '--version', '--verbose'], snapshot, buildenv, stage / 'rustc-version.log', 30)
        run_capture(['cargo', '--version', '--verbose'], snapshot, buildenv, stage / 'cargo-version.log', 30)
        if args.refresh_snapshot_lock:
            run_capture(['cargo', 'generate-lockfile', '--offline', '--manifest-path', manifest], snapshot, buildenv, root / 'lock.log', args.timeout)
        elif args.lockfile:
            report['supplied_lockfile'] = str(args.lockfile.resolve())
            shutil.copy2(args.lockfile, manifest.parent / 'Cargo.lock')
        lock = manifest.parent / 'Cargo.lock'
        report['build_lock_sha256'] = digest(lock)
        shutil.copy2(lock, stage / 'Cargo.lock')
        run_capture(['cargo', 'tree', '--offline', '--locked', '--manifest-path', manifest, '--target', TARGET, '-e', 'features'], snapshot, buildenv, stage / 'cargo-features.log', args.timeout)
        run_capture(['cargo', 'build', '--release', '--offline', '--locked', '--manifest-path', manifest, '--target', TARGET, '--bin', 'quotra-widget'], snapshot, buildenv, root / 'build.log', args.timeout)
        built = target / TARGET / 'release' / 'quotra-widget.exe'
        exe = stage / 'quotra-widget.exe'
        shutil.copy2(built, exe)
        report['exe_sha256'] = digest(exe)
        report['exe_bytes'] = exe.stat().st_size
        report['pe'] = pe_imports(exe)
        binary = exe.read_bytes()
        report['snapshot_manifest_path_utf8_present_in_exe'] = str(manifest.parent).encode('utf-8') in binary
        report['legacy_icon_relative_path_utf8_present_in_exe'] = b'../../../src/Quotra.WinUI/Assets/Quotra.ico' in binary
        # Restrict this process's app-data / home and executable search path. This
        # does not replace a Windows sandbox or hide the installed OS runtime.
        isolation = root / 'isolated-user'
        for folder in ('home', 'local', 'roaming', 'temp'):
            (isolation / folder).mkdir(parents=True)
        # Do not pass inherited provider/API tokens or application overrides.
        # This is still not a sandbox: Windows known folders and OS APIs can bypass
        # environment redirection, so re-audit the smoke path after widget changes.
        allowed = ('SystemRoot', 'WINDIR', 'SystemDrive', 'ComSpec', 'PATHEXT',
                   'PROCESSOR_ARCHITECTURE', 'NUMBER_OF_PROCESSORS')
        smokeenv = {k: os.environ[k] for k in allowed if k in os.environ}
        win = Path(os.environ['SystemRoot'])
        smokeenv.update({'USERPROFILE': str(isolation / 'home'), 'HOME': str(isolation / 'home'),
                         'LOCALAPPDATA': str(isolation / 'local'), 'APPDATA': str(isolation / 'roaming'),
                         'TEMP': str(isolation / 'temp'), 'TMP': str(isolation / 'temp'), 'TMPDIR': str(isolation / 'temp'),
                         'PATH': str(win / 'System32') + os.pathsep + str(win)})
        report['smoke'] = smoke(exe, stage, smokeenv, 60)
        require_smoke_success(report['smoke'], stage / 'smoke.log')
        relocated_smoke(stage, root, smokeenv, report)
        report['status'] = 'smoke_passed_not_self_contained'
        print('Smoke passed; diagnostic files:', stage, flush=True)
    except Exception as e:
        report['error'] = f'{type(e).__name__}: {e}'
        print(report['error'], file=sys.stderr, flush=True)
    finally:
        for logfile in ('lock.log', 'build.log'):
            if (root / logfile).is_file():
                shutil.copy2(root / logfile, stage / logfile)
        (stage / 'diagnostic.json').write_text(json.dumps(report, indent=2, ensure_ascii=False) + '\n', encoding='utf-8')
        # Only our selected diagnostic files, never the snapshot or isolated profile.
        archive = root / 'diagnostic.zip'
        with zipfile.ZipFile(archive, 'w', compression=zipfile.ZIP_DEFLATED) as z:
            for f in sorted(stage.rglob('*')):
                if f.is_file():
                    z.write(f, f.relative_to(stage).as_posix())
        print('Diagnostic archive:', archive, flush=True)
    return 0 if report['status'] == 'smoke_passed_not_self_contained' else 1


if __name__ == '__main__':
    sys.exit(main())
