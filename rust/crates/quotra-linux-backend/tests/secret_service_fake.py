# Synthetic-only Secret Service; run solely on a private session bus.
import os
import sys
from gi.repository import Gio, GLib
from cryptography.hazmat.primitives.asymmetric import dh
from cryptography.hazmat.primitives import hashes, padding
from cryptography.hazmat.primitives.kdf.hkdf import HKDF
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

scenario = sys.argv[1]
provider = sys.argv[2]
xml = '''<node>
 <interface name="org.freedesktop.Secret.Service">
  <method name="SearchItems"><arg type="a{ss}" direction="in"/><arg type="ao" direction="out"/><arg type="ao" direction="out"/></method>
  <method name="OpenSession"><arg type="s" direction="in"/><arg type="v" direction="in"/><arg type="v" direction="out"/><arg type="o" direction="out"/></method>
 </interface>
 <interface name="org.freedesktop.Secret.Item"><method name="GetSecret"><arg type="o" direction="in"/><arg type="(oayays)" direction="out"/></method></interface>
 <interface name="org.freedesktop.DBus.Properties"><method name="Get"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method></interface>
</node>'''
node = Gio.DBusNodeInfo.new_for_xml(xml)
conn = Gio.DBusConnection.new_for_address_sync(
    os.environ['DBUS_SESSION_BUS_ADDRESS'],
    Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
    None, None)
item = '/org/freedesktop/secrets/collection/test/item'
session = '/org/freedesktop/secrets/session/test'
prime = int('FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7EDEE386BFB5A899FA5AE9F24117C4B1FE649286651ECE65381FFFFFFFFFFFFFFFF', 16)
params = dh.DHParameterNumbers(prime, 2).parameters()
keys = {}
attributes = {'application': 'quotra-linux', 'provider': provider}
searches = 0
attribute_reads = 0

def release_name(c):
    c.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
                'ReleaseName', GLib.Variant('(s)', ('org.freedesktop.secrets',)),
                None, Gio.DBusCallFlags.NONE, 1000, None)

def malformed_reply(c, invocation):
    reply = Gio.DBusMessage.new_method_reply(invocation.get_message())
    reply.set_body(GLib.Variant('(s)', ('malformed',)))
    c.send_message(reply, Gio.DBusSendMessageFlags.NONE)

def callback(c, sender, path, iface, method, args, invocation):
    global searches, attribute_reads
    if method == 'SearchItems':
        searches += 1
        if args.unpack() != ({'application': 'quotra-linux', 'provider': provider},):
            invocation.return_dbus_error('org.freedesktop.DBus.Error.InvalidArgs', 'bad selectors')
            return
        if scenario == 'error':
            invocation.return_dbus_error('org.freedesktop.Secret.Error.Failed', 'synthetic')
            return
        if scenario == 'timeout':
            return
        if scenario in ('owner', 'owner_locked', 'owner_duplicate', 'owner_malformed'):
            release_name(c)
        if scenario in ('malformed_search', 'owner_malformed'):
            malformed_reply(c, invocation)
            return
        if scenario == 'retag_between' and searches == 1:
            attributes['provider'] = 'opencode-go'
            print('EVENT_RETAG_BETWEEN', flush=True)
        unlocked = [] if scenario in ('missing', 'locked', 'owner', 'owner_locked', 'duplicate_locked') else [item]
        locked = [item] if scenario in ('locked', 'duplicate', 'owner_locked', 'owner_duplicate') else []
        if scenario == 'duplicate_unlocked' or (scenario == 'late_duplicate' and searches == 2):
            unlocked = [item, item]
        if scenario == 'duplicate_locked':
            locked = [item, item]
        if scenario == 'late_missing' and searches == 2:
            unlocked = []
        if scenario == 'late_replaced' and searches == 2:
            unlocked = ['/org/freedesktop/secrets/collection/test/other']
        if scenario == 'late_locked' and searches == 2:
            unlocked, locked = [], [item]
        invocation.return_value(GLib.Variant('(aoao)', (unlocked, locked)))
        return
    if method == 'OpenSession':
        algorithm, client_public = args.unpack()
        if algorithm != 'dh-ietf1024-sha256-aes128-cbc-pkcs7':
            # This marker contains no secret; the Rust test fails if observed.
            print('FORBIDDEN_NON_DH_SESSION', flush=True)
            invocation.return_dbus_error('org.freedesktop.DBus.Error.NotSupported', 'synthetic')
            return
        print('EVENT_DH_ATTEMPT', flush=True)
        if scenario == 'unsupported':
            print('EVENT_DH_REJECTED', flush=True)
            invocation.return_dbus_error('org.freedesktop.DBus.Error.NotSupported', 'synthetic')
            return
        if scenario in ('session_timeout', 'owner_session_timeout'):
            if scenario == 'owner_session_timeout':
                release_name(c)
            invocation.return_dbus_error('org.freedesktop.DBus.Error.NoReply', 'synthetic')
            return
        if scenario == 'session_stalled':
            return
        try:
            private = params.generate_private_key()
            client_key = dh.DHPublicNumbers(int.from_bytes(bytes(client_public), 'big'),
                                            params.parameter_numbers()).public_key()
            shared = private.exchange(client_key)
            keys[sender] = HKDF(algorithm=hashes.SHA256(), length=16, salt=None, info=b'').derive(shared)
            public = private.public_key().public_numbers().y.to_bytes(128, 'big')
            invocation.return_value(GLib.Variant('(vo)', (GLib.Variant('ay', public), session)))
        except Exception as error:
            print('session error:', type(error).__name__, flush=True)
            invocation.return_dbus_error('org.freedesktop.DBus.Error.Failed', 'synthetic')
        return
    if iface == 'org.freedesktop.DBus.Properties' and method == 'Get':
        attribute_reads += 1
        print('EVENT_ATTRIBUTE_' + str(attribute_reads), flush=True)
        if args.unpack() != ('org.freedesktop.Secret.Item', 'Attributes'):
            invocation.return_dbus_error('org.freedesktop.DBus.Error.InvalidArgs', 'bad property')
            return
        if scenario == 'attr_timeout':
            return
        if scenario == 'attr_missing_property':
            invocation.return_dbus_error('org.freedesktop.DBus.Error.UnknownProperty', 'synthetic')
            return
        if scenario in ('owner_attr', 'owner_malformed_attr') or (scenario == 'owner_attr_after' and attribute_reads == 2):
            release_name(c)
        if scenario in ('malformed_attrs', 'owner_malformed_attr'):
            malformed_reply(c, invocation)
            return
        values = dict(attributes)
        if scenario == 'attr_extra':
            values['xdg:schema'] = 'synthetic.Schema'
        if scenario == 'attr_missing_provider' or (scenario == 'attr_late_missing' and attribute_reads == 2):
            values.pop('provider')
        if scenario == 'attr_missing_application':
            values.pop('application')
        if scenario == 'attr_wrong_application':
            values['application'] = 'not-quotra'
        if scenario == 'attr_large':
            values['extra'] = 'x' * 17000
        if scenario == 'attr_many':
            values.update({'extra' + str(i): 'x' for i in range(64)})
        if scenario == 'attr_wrong_type':
            boxed = GLib.Variant('s', 'not attributes')
        elif scenario == 'attr_duplicate_key':
            entries = list(values.items()) + [('provider', 'opencode-go')]
            boxed = GLib.Variant.new_array(GLib.VariantType.new('{ss}'), [
                GLib.Variant.new_dict_entry(GLib.Variant('s', k), GLib.Variant('s', v))
                for k, v in entries])
        else:
            boxed = GLib.Variant('a{ss}', values)
        invocation.return_value(GLib.Variant('(v)', (boxed,)))
        return
    if method == 'GetSecret':
        print('EVENT_GET_SECRET', flush=True)
        if scenario in ('retag_during', 'retag_aba'):
            attributes['provider'] = 'opencode-go'
            print('EVENT_RETAG_DURING', flush=True)
        if scenario == 'owner_locked_secret':
            release_name(c)
        if scenario in ('locked_secret', 'owner_locked_secret'):
            invocation.return_dbus_error('org.freedesktop.Secret.Error.IsLocked', 'synthetic')
            return
        if scenario in ('malformed_secret', 'owner_malformed_secret'):
            if scenario == 'owner_malformed_secret':
                release_name(c)
            malformed_reply(c, invocation)
            return
        if args.unpack() != (session,) or sender not in keys:
            invocation.return_dbus_error('org.freedesktop.DBus.Error.InvalidArgs', 'bad session')
            return
        value = b'synthetic-opencode-key' if scenario in ('retag_during', 'retag_aba') else b'synthetic-key'
        if scenario == 'retag_aba':
            attributes['provider'] = provider
            print('EVENT_RETAG_RESTORED', flush=True)
        if scenario == 'nonutf8': value = b'\xff'
        if scenario == 'oversize': value = b'x' * 8193
        if scenario == 'maxsize': value = b'x' * 8192
        if scenario == 'whitespace': value = b'\t\n'
        if scenario == 'newline': value = b'synthetic-key\n'
        if scenario == 'empty': value = b''
        if scenario == 'owner_secret':
            release_name(c)
        padder = padding.PKCS7(128).padder()
        padded = padder.update(value) + padder.finalize()
        iv = os.urandom(16)
        enc = Cipher(algorithms.AES(keys[sender]), modes.CBC(iv)).encryptor()
        encrypted = enc.update(padded) + enc.finalize()
        if scenario == 'bad_ciphertext': encrypted = b'x' * 15
        if scenario == 'large_ciphertext': encrypted = b'x' * (16 * 1024)
        if scenario == 'huge_ciphertext': encrypted = b'x' * (1024 * 1024)
        returned = '/org/freedesktop/secrets/session/other' if scenario == 'wrong_session' else session
        if scenario == 'bad_params': iv = b'x'
        invocation.return_value(GLib.Variant('((oayays))', ((returned, iv, encrypted, 'text/plain'),)))
        return
    invocation.return_dbus_error('org.freedesktop.DBus.Error.UnknownMethod', 'synthetic')

conn.register_object('/org/freedesktop/secrets', node.interfaces[0], callback, None, None)
conn.register_object(item, node.interfaces[1], callback, None, None)
conn.register_object(item, node.interfaces[2], callback, None, None)
reply = conn.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
                       'RequestName', GLib.Variant('(su)', ('org.freedesktop.secrets', 4)),
                       GLib.VariantType.new('(u)'), Gio.DBusCallFlags.NONE, 1000, None)
assert reply.unpack() == (1,)
print('ready', flush=True)
GLib.MainLoop().run()
