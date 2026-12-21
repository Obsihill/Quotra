#!/usr/bin/env python3
"""Offline synthetic integration: run as root in disposable mount/PID/network namespaces.

All writable test state is a tmpfs inside QUOTRA_TEST_SCRATCH_ROOT. The chroot
contains no real home, credentials, settings, network configuration or Claude.
"""
import ctypes
import datetime
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

scratch = Path(os.environ["QUOTRA_TEST_SCRATCH_ROOT"])
exe = Path(os.environ["QUOTRA_TEST_BINARY"])
assert scratch.is_absolute() and exe.is_absolute()
root = Path(tempfile.mkdtemp(prefix="quotra-linux-statusline-", dir=scratch))
mounted = False
proc_mounted = False
checks = 0
WARNING = b"collection unavailable: producer account provenance cannot be verified"
libc = ctypes.CDLL(None, use_errno=True)
libc.inotify_add_watch.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_uint32]
libc.inotify_add_watch.restype = ctypes.c_int
IN_ALL_EVENTS = 0x00000fff


def check(condition):
    global checks
    assert condition
    checks += 1


def invoke(*args, data=b"", expected=0, watched=()):
    # Observe opens as well as writes, including transient files, in each watched
    # synthetic home/directory. A watched credential must not even be opened.
    fd = libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
    assert fd >= 0
    try:
        for path in watched:
            assert libc.inotify_add_watch(fd, os.fsencode(path), IN_ALL_EVENTS) >= 0
        p = subprocess.run(["/usr/sbin/chroot", str(root), "/bin/quotra-linux-statusline", *args], input=data, capture_output=True, env={"HOME": "/home/synthetic", "PATH": "/bin:/usr/bin"}, timeout=10)
        try:
            events = os.read(fd, 65536)
        except BlockingIOError:
            events = b""
    finally:
        os.close(fd)
    check(p.returncode == expected)
    if watched:
        check(events == b"")
    return p


def install_libs(binary):
    out = subprocess.check_output(["/usr/bin/ldd", str(binary)], text=True)
    assert "not found" not in out
    for source in re.findall(r"(?<!\S)(/[^\s()]+)", out):
        source = Path(source)
        target = root / str(source).lstrip("/")
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)
        target.chmod(0o755)


def refused_install(home_arg, watched=()):
    for action in ("install", "prepare-install"):
        p = invoke(action, "--home", home_arg, expected=4, watched=watched)
        check(p.stdout == b"" and WARNING in p.stderr)


def shown(p, line):
    check(p.stdout == line and WARNING in p.stderr)
    check(b"PRIVATE-INPUT" not in p.stdout + p.stderr)


try:
    subprocess.run(["/usr/bin/mount", "-t", "tmpfs", "-o", "mode=0755,size=192m", "tmpfs", str(root)], check=True)
    mounted = True
    (root / "proc").mkdir()
    subprocess.run(["/usr/bin/mount", "-t", "proc", "-o", "nosuid,nodev,noexec", "proc", str(root / "proc")], check=True)
    proc_mounted = True
    (root / "bin").mkdir()
    shutil.copyfile(exe, root / "bin/quotra-linux-statusline")
    os.chmod(root / "bin/quotra-linux-statusline", 0o755)
    install_libs(exe)
    shutil.copyfile("/bin/sh", root / "bin/sh")
    os.chmod(root / "bin/sh", 0o755)
    install_libs(Path("/bin/sh"))
    home = root / "home/synthetic/.claude"
    home.mkdir(parents=True, mode=0o700)
    (root / "home").chmod(0o755)
    (root / "home/synthetic").chmod(0o700)
    home_arg = "/home/synthetic/.claude"
    settings = home / "settings.json"
    creds = home / ".credentials.json"
    now = int(datetime.datetime.now(datetime.timezone.utc).timestamp())
    payload = json.dumps({"session_id": "synthetic-session", "private": "PRIVATE-INPUT", "model": {"display_name": "Synthetic\u061cmodel\u202ename\u001b!"}, "rate_limits": {"five_hour": {"used_percentage": 12, "resets_at": now + 3600}, "seven_day": {"used_percentage": 42, "resets_at": now + 7200}}}).encode()
    line = b"Synthetic model name ! | 5h: 12% | 7d: 42%\n"
    p = invoke("display", data=payload, watched=(home,))
    check(p.stdout == line and p.stderr == b"")
    check("\u061c".encode() not in p.stdout and "\u202e".encode() not in p.stdout)

    # Missing directory: neither collection nor either install action creates it.
    missing = "/home/synthetic/missing/.claude"
    parent = root / "home/synthetic"
    shown(invoke("collect", "--home", missing, data=payload, watched=(parent,)), line)
    refused_install(missing, watched=(parent,))
    check(not (parent / "missing").exists())

    # Existing home with missing destination/settings and synthetic credential A.
    creds.write_bytes(b"synthetic-credential-A")
    creds.chmod(0o600)
    watched = (home, creds)
    shown(invoke("collect", "--home", home_arg, data=payload, watched=watched), line)
    check(creds.read_bytes() == b"synthetic-credential-A")
    check(not (home / "quotra").exists() and not settings.exists())
    refused_install(home_arg, watched=watched)
    check(not settings.exists() and not (home / "quotra").exists())
    check(invoke("uninstall", "--home", home_arg).stdout == b"")
    check(invoke("prepare-uninstall", "--home", home_arg).stdout == b"")
    check(not settings.exists())

    # A previous untrusted payload from A plus current credential B must never
    # cause publication, including replacement of a foreign private destination.
    quotra = home / "quotra"
    quotra.mkdir(mode=0o700)
    sample_path = quotra / "statusline-usage.json"
    foreign_sample = b'foreign owner\x00\xff\nnot a Quotra sample'
    sample_path.write_bytes(foreign_sample)
    sample_path.chmod(0o600)
    creds.write_bytes(b"synthetic-credential-B")
    original = b'{"other":[ 123456789012345678901234567890, {"x":0.1234567890123456789} ]}'
    settings.write_bytes(original)
    settings.chmod(0o600)
    watched = (home, quotra, sample_path, creds, settings)
    shown(invoke("collect", "--home", home_arg, data=payload, watched=watched), line)
    check(sample_path.read_bytes() == foreign_sample and creds.read_bytes() == b"synthetic-credential-B")
    check(settings.read_bytes() == original and sorted(p.name for p in quotra.iterdir()) == ["statusline-usage.json"])
    refused_install(home_arg, watched=watched)
    check(settings.read_bytes() == original and sample_path.read_bytes() == foreign_sample)
    sample_path.unlink()
    shown(invoke("collect", "--home", home_arg, data=payload, watched=(home, quotra, creds, settings)), line)
    check(not sample_path.exists() and not list(quotra.iterdir()))

    # Synthetic legacy setting: preview removal, but never overwrite the file.
    managed = "'/bin/quotra-linux-statusline' collect --home '/home/synthetic/.claude'"
    installed = json.dumps({"other": [1, 2], "statusLine": {"type": "command", "command": managed}}).encode()
    settings.write_bytes(installed)
    refused_install(home_arg, watched=(home, settings, creds, quotra))
    invoke("uninstall", "--home", home_arg, expected=4)
    plan = invoke("prepare-uninstall", "--home", home_arg).stdout
    check(json.loads(plan) == {"other": [1, 2]})
    check(settings.read_bytes() == installed)
    # The previously installed synthetic command remains display-only.
    p = subprocess.run(["/usr/sbin/chroot", str(root), "/bin/sh", "-c", managed], input=payload, capture_output=True, env={"HOME": "/home/synthetic", "PATH": "/bin:/usr/bin"}, timeout=10)
    check(p.returncode == 0)
    shown(p, line)
    check(not sample_path.exists() and settings.read_bytes() == installed)

    # Retain negative settings cases: foreign/null/padded status, duplicate keys,
    # links and unsafe modes must not be altered by refusal or removal preview.
    for raw in (b'{"statusLine":{"type":"command","command":"user-command"}}', b'{"statusLine":null}', json.dumps({"statusLine": {"type": "command", "command": managed, "padding": 3}}).encode(), b'{"nested":{"x":1,"x":2}}'):
        settings.write_bytes(raw)
        refused_install(home_arg, watched=(home, settings))
        invoke("prepare-uninstall", "--home", home_arg, expected=4)
        invoke("uninstall", "--home", home_arg, expected=4)
        check(settings.read_bytes() == raw)
    settings.unlink()
    target = home / "external"
    target.write_bytes(b"unchanged")
    target.chmod(0o600)
    settings.symlink_to("external")
    refused_install(home_arg, watched=(home, target))
    invoke("prepare-uninstall", "--home", home_arg, expected=4)
    check(target.read_bytes() == b"unchanged" and settings.is_symlink())
    settings.unlink()
    os.link(target, settings)
    refused_install(home_arg, watched=(home, target))
    invoke("prepare-uninstall", "--home", home_arg, expected=4)
    check(target.read_bytes() == b"unchanged" and settings.stat().st_nlink == 2)
    settings.unlink()
    settings.write_bytes(b"{}")
    settings.chmod(0o644)
    refused_install(home_arg, watched=(home, settings))
    invoke("prepare-uninstall", "--home", home_arg, expected=4)
    check(settings.read_bytes() == b"{}" and settings.stat().st_mode & 0o777 == 0o644)

    # No credential is needed; malformed input is rejected without being logged.
    creds.unlink()
    shown(invoke("collect", "--home", home_arg, data=payload, watched=(home, quotra, settings)), line)
    check(not sample_path.exists())
    p = invoke("display", data=b"not-json", expected=3)
    check(b"not-json" not in p.stderr)
    p = invoke("collect", "--home", home_arg, data=b"not-json PRIVATE-INPUT", expected=3, watched=(home, quotra, settings))
    check(WARNING in p.stderr and b"PRIVATE-INPUT" not in p.stderr and p.stdout == b"")
    quoted_home = root / "home/synthetic/claude's home"
    quoted_home.mkdir(mode=0o700)
    quoted_arg = "/home/synthetic/claude's home"
    refused_install(quoted_arg, watched=(quoted_home,))
    shown(invoke("collect", "--home", quoted_arg, data=payload, watched=(quoted_home,)), line)
    check(not (quoted_home / "settings.json").exists() and not (quoted_home / "quotra").exists())
    print(f"synthetic chroot integration: {checks} assertions passed")
finally:
    if proc_mounted:
        subprocess.run(["/usr/bin/umount", str(root / "proc")], check=True)
    if mounted:
        subprocess.run(["/usr/bin/umount", str(root)], check=True)
    root.rmdir()
