"""Private-session synthetic StatusNotifierWatcher probe; see README first."""
import os
import re
import subprocess
import sys
import threading
import time
from pathlib import Path
import gi
gi.require_version('Atspi', '2.0')
from gi.repository import Gio, GLib
from gi.repository import Atspi

if os.environ.get('QUOTRA_TEST_ISOLATED') != '1' or len(sys.argv) != 2:
    sys.exit('Run only inside the isolated Xvfb/private-D-Bus setup in README.')
if os.environ.get('GTK_A11Y') != 'atspi':
    sys.exit('Set GTK_A11Y=atspi to verify real popup controls.')
Atspi.init()
exe = sys.argv[1]
# A copied reference directory lets relocation tests remove the build source.
reference = Path(os.environ.get('QUOTRA_TRAY_REFERENCE_DIR',
                               Path(__file__).resolve().parent.parent / 'assets'))
conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)
xml = '''<node><interface name="org.kde.StatusNotifierWatcher">
<method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method>
<property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
<property name="RegisteredStatusNotifierItems" type="as" access="read"/>
<property name="ProtocolVersion" type="i" access="read"/>
</interface></node>'''
items = []
def method(c, sender, path, iface, name, args, inv):
    print('REGISTER', sender, args.unpack(), flush=True)
    items.append(sender)
    inv.return_value(None)
def prop(c, sender, path, iface, name):
    return {'IsStatusNotifierHostRegistered': GLib.Variant('b', True),
            'RegisteredStatusNotifierItems': GLib.Variant('as', items),
            'ProtocolVersion': GLib.Variant('i', 0)}[name]
info = Gio.DBusNodeInfo.new_for_xml(xml).interfaces[0]
conn.register_object('/StatusNotifierWatcher', info, method, prop, None)
def name_request(method):
    params = GLib.Variant('(su)', ('org.kde.StatusNotifierWatcher', 0)) if method == 'RequestName' else GLib.Variant('(s)', ('org.kde.StatusNotifierWatcher',))
    return conn.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', method, params, None, 0, 1000, None)
name_request('RequestName')
loop = GLib.MainLoop()
procs, errors = [], []
def run(*args):
    r = subprocess.run(args, text=True, capture_output=True, timeout=5)
    if r.returncode: raise RuntimeError(f'{args} exit {r.returncode}: {r.stderr}')
    print('>', *args, ':', r.stdout.strip(), flush=True)
    return r.stdout.strip()
def wait_for(predicate, seconds=12):
    for _ in range(seconds * 10):
        v = predicate()
        if v: return v
        time.sleep(.1)
    raise RuntimeError('timed out')
def dbus(item, path, method, *args):
    return run('gdbus', 'call', '--session', '--dest', item, '--object-path', path, '--method', method, '--', *args)
def item_property(item, prop):
    reply = conn.call_sync(item, '/StatusNotifierItem', 'org.freedesktop.DBus.Properties', 'Get',
                           GLib.Variant('(ss)', ('org.kde.StatusNotifierItem', prop)),
                           GLib.VariantType.new('(v)'), Gio.DBusCallFlags.NONE, 5000, None)
    return reply.get_child_value(0).get_variant()
def check_icon(item):
    # The specification prefers IconName when both exist: the generic name must
    # not mask the branded pixmaps. Compare every returned pixel, not a sample.
    assert item_property(item, 'IconName').unpack() == ''
    images = item_property(item, 'IconPixmap')
    assert images.get_type_string() == 'a(iiay)', images.get_type_string()
    pixmaps = images.unpack()
    assert [(w, h) for w, h, _ in pixmaps] == [(s, s) for s in (16, 32, 48, 64)]
    for w, h, data in pixmaps:
        rgba = (reference / f'quotra-{w}.rgba').read_bytes()
        assert len(rgba) == w * h * 4
        expected = bytearray(len(rgba))
        expected[0::4], expected[1::4] = rgba[3::4], rgba[0::4]
        expected[2::4], expected[3::4] = rgba[1::4], rgba[2::4]
        argb = bytes(data)
        assert len(argb) == w * h * 4 and argb == expected, f'{w}x{h} pixmap differs'
        alphas = argb[0::4]
        assert 0 in alphas and 255 in alphas and any(0 < a < 255 for a in alphas)
    print('ICON_PIXMAP_ARGB_VERIFIED', [(w, h) for w, h, _ in pixmaps], flush=True)
def shown_button(name):
    # Search the isolated accessibility tree, not an assumed popup coordinate.
    # SHOWING is important: GTK retains the menu widgets while it is closed.
    todo = [Atspi.get_desktop(0)]
    while todo:
        node = todo.pop()
        try:
            state = node.get_state_set()
            if (node.get_role() == Atspi.Role.PUSH_BUTTON and node.get_name() == name
                    and state.contains(Atspi.StateType.SHOWING)):
                return node
            todo.extend(node.get_child_at_index(i) for i in range(node.get_child_count()))
        except (GLib.Error, AttributeError):
            continue
    return None
def popup_window():
    result = subprocess.run(['xdotool', 'search', '--onlyvisible', '--name', '^quotra-linux$'],
                            text=True, capture_output=True)
    for window in result.stdout.splitlines():
        info = subprocess.run(['xwininfo', '-id', window], text=True, capture_output=True).stdout
        fields = {}
        for key in ('Absolute upper-left X', 'Absolute upper-left Y', 'Width', 'Height'):
            match = re.search(r'^\s*' + re.escape(key) + r':\s*(-?\d+)', info, re.M)
            if match: fields[key] = int(match.group(1))
        if len(fields) == 4 and fields['Width'] > 10 and fields['Height'] > 10 and 'Map State: IsViewable' in info:
            return window, fields
    return None
def activate_button(name):
    window, bounds = wait_for(popup_window)
    # A surface can map before GTK finishes installing its controls/grab.
    time.sleep(.5)
    assert popup_window() and popup_window()[0] == window, 'popup dismissed before interaction'
    width = int(os.environ['QUOTRA_TEST_SCREEN_WIDTH'])
    height = int(os.environ['QUOTRA_TEST_SCREEN_HEIGHT'])
    x, y = bounds['Absolute upper-left X'], bounds['Absolute upper-left Y']
    w, h = bounds['Width'], bounds['Height']
    # GTK shadow pixels may extend a few pixels past the monitor.
    assert x >= -4 and y >= -4 and x+w <= width+4 and y+h <= height+4, bounds
    node = wait_for(lambda: shown_button(name))
    action = node.get_action_iface()
    assert action.get_n_actions() > 0 and action.do_action(0), name
    print('POPUP_ACCESSIBILITY_ACTION', name, window, bounds, flush=True)
def drive():
    try:
        procs.append(subprocess.Popen(['openbox'], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        time.sleep(.8)
        app = subprocess.Popen([exe, '--demo'], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        procs.append(app)
        item = wait_for(lambda: items[-1] if items else None)
        wid = wait_for(lambda: subprocess.run(['xdotool', 'search', '--onlyvisible', '--name', 'Quotra.*DEMO'], text=True, capture_output=True).stdout.strip().splitlines()[:1])[-1]
        print('APP_WINDOW', wid, flush=True)
        check_icon(item)
        assert 'Map State: IsViewable' in run('xwininfo', '-id', wid)
        print('REGISTRATION_WINDOW_VISIBLE', flush=True)
        layout = dbus(item, '/MenuBar', 'com.canonical.dbusmenu.GetLayout', '0', '-1', '[]')
        assert all(s in layout for s in ('Show Quotra', 'Refresh', 'Quit')), layout
        dbus(item, '/MenuBar', 'com.canonical.dbusmenu.Event', '2', 'clicked', '<0>', '0')
        run('xdotool', 'windowminimize', wid)
        wait_for(lambda: 'Map State: IsUnMapped' in run('xwininfo', '-id', wid), 5)
        dbus(item, '/MenuBar', 'com.canonical.dbusmenu.Event', '1', 'clicked', '<0>', '0')
        wait_for(lambda: 'Map State: IsViewable' in run('xwininfo', '-id', wid), 5)
        print('SHOW_RESTORED_MINIMIZED_WINDOW', flush=True)
        dbus(item, '/StatusNotifierItem', 'org.kde.StatusNotifierItem.Activate', '0', '0')
        # Hosts which call ContextMenu rather than render DBusMenu must get the
        # actual bar popup after the window is restored, not just a method reply.
        run('xdotool', 'windowminimize', wid)
        wait_for(lambda: 'Map State: IsUnMapped' in run('xwininfo', '-id', wid), 5)
        # Move off the bar: the Xvfb default pointer can hover a provider and
        # open a different popup when the minimized window is restored.
        run('xdotool', 'mousemove', '10', '10')
        wait_for(lambda: not popup_window(), 5)
        dbus(item, '/StatusNotifierItem', 'org.kde.StatusNotifierItem.ContextMenu', '0', '0')
        wait_for(lambda: 'Map State: IsViewable' in run('xwininfo', '-id', wid), 5)
        wait_for(popup_window)
        dbus(item, '/StatusNotifierItem', 'org.kde.StatusNotifierItem.ContextMenu', '0', '0')
        activate_button('새로고침')
        try:
            wait_for(lambda: not popup_window(), 5)
        except RuntimeError:
            print('POPUP_REMAINED', popup_window(), 'PROCESS', app.poll(), flush=True)
            raise
        print('CONTEXT_POPUP_REFRESH_ACTIVATED', flush=True)
        name_request('ReleaseName')
        time.sleep(6)
        assert subprocess.run(['xdotool', 'search', '--onlyvisible', '--name', 'Quotra.*DEMO'], capture_output=True).returncode == 0
        print('WATCHER_LOST_WINDOW_VISIBLE', flush=True)
        name_request('RequestName')
        wait_for(lambda: len(items) >= 2, 12)
        print('WATCHER_RESTART_REGISTERED', flush=True)
        check_icon(items[-1])
        dbus(item, '/StatusNotifierItem', 'org.kde.StatusNotifierItem.ContextMenu', '0', '0')
        activate_button('종료')
        print('APP_EXIT', app.wait(timeout=8), flush=True)
        err = app.stderr.read()
        print('APP_STDERR', err, flush=True)
        assert app.returncode == 0 and 'CRITICAL' not in err and 'panicked' not in err
    except Exception as e:
        errors.append(str(e))
        print('ERROR', repr(e), flush=True)
    finally:
        for p in reversed(procs):
            if p.poll() is None:
                p.terminate()
                try: p.wait(timeout=3)
                except subprocess.TimeoutExpired: p.kill(); p.wait()
        GLib.idle_add(loop.quit)
threading.Thread(target=drive, daemon=True).start()
loop.run()
if errors: sys.exit(1)
