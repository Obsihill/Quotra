# Read-only child. The parent clears the environment and enforces a deadline.
import ctypes
import os
import resource
import sys

# Do not write credential-bearing core dumps. Bound even malformed D-Bus replies.
resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
soft, hard = resource.getrlimit(resource.RLIMIT_AS)
limit = 384 * 1024 * 1024
if soft != resource.RLIM_INFINITY:
    limit = min(limit, soft)
if hard != resource.RLIM_INFINITY:
    limit = min(limit, hard)
resource.setrlimit(resource.RLIMIT_AS, (limit, hard))

import gi
gi.require_version('Secret', '1')
from gi.repository import Gio, GLib, Secret

UNAVAILABLE, LOCKED, DUPLICATE, UNSUPPORTED, OWNER, TIMEOUT, INVALID, OVERSIZE = range(11, 19)
DH = 'dh-ietf1024-sha256-aes128-cbc-pkcs7'
# Filters must remain alive until the process exits, including their C callbacks.
FILTERS = []

class Failure(Exception):
    def __init__(self, code):
        self.code = code

def glib_failure(error):
    remote = Gio.DBusError.get_remote_error(error)
    if (error.matches(Gio.io_error_quark(), Gio.IOErrorEnum.TIMED_OUT)
            or any(error.matches(Gio.dbus_error_quark(), code) for code in (
                Gio.DBusError.NO_REPLY, Gio.DBusError.TIMEOUT, Gio.DBusError.TIMED_OUT))
            or remote in ('org.freedesktop.DBus.Error.NoReply',
                          'org.freedesktop.DBus.Error.Timeout',
                          'org.freedesktop.DBus.Error.TimedOut')):
        return TIMEOUT
    if remote == 'org.freedesktop.Secret.Error.IsLocked':
        return LOCKED
    if remote in ('org.freedesktop.Secret.Error.NotSupported',
                  'org.freedesktop.DBus.Error.NotSupported',
                  'org.freedesktop.DBus.Error.UnknownMethod'):
        return UNSUPPORTED
    return UNAVAILABLE

def invoke(conn, destination, path, interface, method, parameters):
    try:
        return conn.call_sync(destination, path, interface, method, parameters, None,
                              Gio.DBusCallFlags.NO_AUTO_START, 1000, None)
    except GLib.Error as error:
        raise Failure(glib_failure(error))

def owner_of(conn):
    result = invoke(conn, 'org.freedesktop.DBus', '/org/freedesktop/DBus',
                    'org.freedesktop.DBus', 'GetNameOwner',
                    GLib.Variant('(s)', ('org.freedesktop.secrets',)))
    if result.get_type_string() != '(s)':
        raise Failure(UNSUPPORTED)
    owner = result.get_child_value(0).get_string()
    if not owner.startswith(':'):
        raise Failure(UNSUPPORTED)
    return owner

def bus_id(conn):
    result = invoke(conn, 'org.freedesktop.DBus', '/org/freedesktop/DBus',
                    'org.freedesktop.DBus', 'GetId', None)
    if result.get_type_string() != '(s)':
        raise Failure(UNSUPPORTED)
    value = result.get_child_value(0).get_string()
    if not value:
        raise Failure(UNSUPPORTED)
    return value

def confirm(conn, expected):
    try:
        owner = owner_of(conn)
    except Failure as error:
        if error.code == TIMEOUT:
            raise
        raise Failure(OWNER)
    if owner != expected:
        raise Failure(OWNER)

def service_call(conn, owner, path, interface, method, parameters):
    try:
        return invoke(conn, owner, path, interface, method, parameters)
    except Failure as error:
        if error.code != TIMEOUT:
            confirm(conn, owner)
        raise

def search(conn, owner, args):
    result = service_call(conn, owner, '/org/freedesktop/secrets',
                          'org.freedesktop.Secret.Service', 'SearchItems', args)
    # Check ownership before interpreting even a malformed or locked reply.
    confirm(conn, owner)
    if result.get_type_string() != '(aoao)':
        raise Failure(UNSUPPORTED)
    unlocked, locked = result.get_child_value(0), result.get_child_value(1)
    count = unlocked.n_children() + locked.n_children()
    if count > 1:
        raise Failure(DUPLICATE)
    if locked.n_children():
        raise Failure(LOCKED)
    if count == 0:
        return None
    item = unlocked.get_child_value(0).get_string()
    if item == '/':
        raise Failure(UNSUPPORTED)
    return item

def check_attributes(conn, owner, item, provider):
    result = service_call(conn, owner, item, 'org.freedesktop.DBus.Properties', 'Get',
                          GLib.Variant('(ss)', ('org.freedesktop.Secret.Item', 'Attributes')))
    # Never trust attributes returned by a service that lost its name.
    confirm(conn, owner)
    if result.get_type_string() != '(v)':
        raise Failure(INVALID)
    attributes = result.get_child_value(0).get_variant()
    if attributes.get_type_string() != 'a{ss}':
        raise Failure(INVALID)
    if attributes.get_size() > 16384 or attributes.n_children() > 64:
        raise Failure(OVERSIZE)
    values = {}
    for i in range(attributes.n_children()):
        entry = attributes.get_child_value(i)
        key = entry.get_child_value(0).get_string()
        value = entry.get_child_value(1).get_string()
        # A malformed D-Bus dictionary can contain repeated keys.
        if key in values:
            raise Failure(INVALID)
        values[key] = value
    if values.get('application') != 'quotra-linux' or values.get('provider') != provider:
        raise Failure(INVALID)

def add_encrypted_only(conn, guard):
    # libsecret can retry with a plain session after a server rejects DH. Install
    # a GDBus outbound filter before ensure_session to prevent that retry. Use
    # the C ABI because PyGObject's transfer-full message callback was unstable
    # during testing. GDBus transfers ownership of each message to the filter.
    gio = ctypes.CDLL('libgio-2.0.so.0')
    glib = ctypes.CDLL('libglib-2.0.so.0')
    gobject = ctypes.CDLL('libgobject-2.0.so.0')
    void = ctypes.c_void_p
    getter = ctypes.pythonapi.PyCapsule_GetPointer
    getter.argtypes = [ctypes.py_object, ctypes.c_char_p]
    getter.restype = void
    gio.g_dbus_message_get_member.argtypes = [void]
    gio.g_dbus_message_get_member.restype = ctypes.c_char_p
    gio.g_dbus_message_get_body.argtypes = [void]
    gio.g_dbus_message_get_body.restype = void
    glib.g_variant_get_type_string.argtypes = [void]
    glib.g_variant_get_type_string.restype = ctypes.c_char_p
    glib.g_variant_get_child_value.argtypes = [void, ctypes.c_size_t]
    glib.g_variant_get_child_value.restype = void
    glib.g_variant_get_string.argtypes = [void, void]
    glib.g_variant_get_string.restype = ctypes.c_char_p
    glib.g_variant_unref.argtypes = [void]
    gobject.g_object_unref.argtypes = [void]
    callback_type = ctypes.CFUNCTYPE(void, void, void, ctypes.c_int, void)

    @callback_type
    def filter_callback(connection, message, incoming, data):
        if not incoming and gio.g_dbus_message_get_member(message) == b'OpenSession':
            allowed = False
            try:
                body = gio.g_dbus_message_get_body(message)
                if body and glib.g_variant_get_type_string(body) == b'(sv)':
                    child = glib.g_variant_get_child_value(body, 0)
                    try:
                        allowed = glib.g_variant_get_string(child, None) == DH.encode('ascii')
                    finally:
                        glib.g_variant_unref(child)
            except Exception:
                pass
            if not allowed:
                guard['blocked'] = True
                try:
                    guard['cancel'].cancel()
                except BaseException:
                    pass
                gobject.g_object_unref(message)
                return None
        return message

    gio.g_dbus_connection_add_filter.argtypes = [void, callback_type, void, void]
    gio.g_dbus_connection_add_filter.restype = ctypes.c_uint
    ptr = getter(conn.__gpointer__, None)
    if not ptr or not gio.g_dbus_connection_add_filter(ptr, filter_callback, None, None):
        raise Failure(UNAVAILABLE)
    guard['callback'] = filter_callback
    guard['libs'] = (gio, glib, gobject)
    FILTERS.append(guard)

def lookup():
    provider = sys.argv[1]
    if provider not in ('commandcode', 'opencode-go', 'openai-credit'):
        raise Failure(UNAVAILABLE)
    address = os.environ.get('DBUS_SESSION_BUS_ADDRESS')
    if not address:
        raise Failure(UNAVAILABLE)
    flags = (Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT |
             Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION)
    try:
        first = Gio.DBusConnection.new_for_address_sync(address, flags, None, None)
    except GLib.Error:
        raise Failure(UNAVAILABLE)
    owner = owner_of(first)
    first_bus = bus_id(first)
    args = GLib.Variant('(a{ss})', ({'application': 'quotra-linux', 'provider': provider},))
    item = search(first, owner, args)
    if item is None:
        return None
    guard = {'blocked': False, 'cancel': Gio.Cancellable.new()}
    try:
        service = Secret.Service.open_sync(Secret.Service.__gtype__, owner,
                                           Secret.ServiceFlags.NONE, None)
        conn = service.get_connection()
        if bus_id(conn) != first_bus:
            raise Failure(OWNER)
        confirm(conn, owner)
        add_encrypted_only(conn, guard)
        service.ensure_session_sync(guard['cancel'])
    except GLib.Error as error:
        confirm(first, owner)
        if guard['blocked']:
            raise Failure(UNSUPPORTED)
        raise Failure(glib_failure(error))
    if service.get_session_algorithms() != DH:
        raise Failure(UNSUPPORTED)
    session = service.get_session_dbus_path()
    if not session or session == '/':
        raise Failure(UNSUPPORTED)
    check_attributes(conn, owner, item, provider)
    result = service_call(conn, owner, item, 'org.freedesktop.Secret.Item',
                          'GetSecret', GLib.Variant('(o)', (session,)))
    # Do not decode or publish a secret when its item no longer has the
    # requested selector, or when the match became missing/ambiguous/locked.
    confirm(conn, owner)
    check_attributes(conn, owner, item, provider)
    if search(conn, owner, args) != item:
        raise Failure(INVALID)
    if result.get_type_string() != '((oayays))':
        raise Failure(UNSUPPORTED)
    secret = result.get_child_value(0)
    if secret.get_child_value(0).get_string() != session:
        raise Failure(UNSUPPORTED)
    if secret.get_child_value(1).n_children() != 16:
        raise Failure(UNSUPPORTED)
    encrypted_length = secret.get_child_value(2).n_children()
    if encrypted_length > 8208:
        raise Failure(OVERSIZE)
    if encrypted_length < 16 or encrypted_length % 16:
        raise Failure(INVALID)
    try:
        value = service.decode_dbus_secret(secret)
    except GLib.Error:
        raise Failure(INVALID)
    if value is None:
        raise Failure(INVALID)
    raw = bytes(value.get())
    if len(raw) > 8192:
        raise Failure(OVERSIZE)
    # Match the previous secret-tool adapter's trailing CR/LF handling.
    raw = raw.rstrip(b'\r\n')
    try:
        text = raw.decode('utf-8')
    except UnicodeDecodeError:
        raise Failure(INVALID)
    if not text.strip():
        raise Failure(INVALID)
    confirm(conn, owner)
    return raw

try:
    result = lookup()
    frame = b'QSS1M\n' if result is None else b'QSS1F\n' + result
    pos = 0
    while pos < len(frame):
        pos += os.write(1, frame[pos:])
    # Avoid finalizing ctypes callbacks while GDBus's worker thread still runs.
    os._exit(0)
except Failure as failure:
    os._exit(failure.code)
except BaseException:
    os._exit(UNAVAILABLE)
