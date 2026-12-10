"""Generate a synthetic repaint corpus using the unmodified pinned C# buffer.

Compiler/oracle use the isolated offline setup from generate.py. Never runs
Claude, reads a real account or renders a visible window.
"""
from pathlib import Path
import hashlib
import random

base = Path(__file__).with_name('generate.py').read_text(encoding='utf-8')
prefix = base[:base.index('rng = random.Random')]
suffix = base[base.index('# Use an isolated dotnet home'):]
suffix = suffix.replace('len(captures) == 600', 'len(captures) == 300')
suffix = suffix.replace('tests/oracle_usage.json', 'tests/oracle_screen.json')
suffix = suffix.replace('original C# usage-parser outcomes', 'original C# terminal-buffer outcomes')
namespace: dict = {'__file__': __file__}
exec(compile(prefix, str(__file__), 'exec'), namespace)
source = namespace['repo'] / 'src/Quotra.WinUI/Interop/ClaudePseudoConsole.cs'
data = source.read_bytes().replace(b'\r\n', b'\n')
blob = hashlib.sha1(b'blob ' + str(len(data)).encode() + b'\0' + data).hexdigest()
if blob != '15a46243760b6e4b5bc68b94a3d5503f67209d6c':
    raise SystemExit('Original terminal source does not match pinned git blob')
text = data.decode('utf-8-sig')
original = text[text.index('    private sealed class TerminalBuffer('):text.index('    [DllImport', text.index('    private sealed class TerminalBuffer('))]
program = '''using System;
using System.Linq;
using System.Text;
using System.Text.Json;
class Program {
''' + original + '''
static void Main() {
    var inputs = JsonSerializer.Deserialize<string[]>(Console.In.ReadToEnd())!;
    var results = inputs.Select(input => {
        var terminal = new TerminalBuffer(120, 40);
        terminal.Write(input.AsSpan());
        return new { input, screen = terminal.ToString(), row = terminal.CursorRow };
    });
    Console.Write(JsonSerializer.Serialize(results));
}
}
'''
namespace['program'].write_text(program, encoding='utf-8')
usage = 'Current session\r\n17% used\r\nCurrent week (all models)\r\n42% used'
captures = [
    usage,
    '\x1b[2J\x1b[H' + usage,
    'Current session\r\n99% used\r\nCurrent week (all models)\r\n88% used'
      + '\x1b[2;1H\x1b[2K17% used\x1b[4;1H\x1b[2K42% used',
    'Welcome\r\n❯\r\n────────────────\r\n? for shortcuts\x1b[2;1H',
    '\x1b[?1049h\x1b[?25l\x1b[32m' + usage + '\x1b[0m\x1b[?25h',
    'stale\x1bc' + usage,
    'x' * 121,
    '\r\n'.join(str(i) for i in range(45)),
    'abcdef\x1b[3D\x1b[Kxy',
    'abcdef\x1b[3D\x1b[1Kxy',
    'abc\r\ndef\x1b[1;2H\x1b[JZ',
    '\x1b]0;synthetic\x07' + usage,
    '\x1b]0;synthetic\x1b\\' + usage,
    'abc\bX\tY',
    'one\r\ntwo\x1b[A\rONE',
    'one\x1b[B\rTWO',
    'abc\x1b[3Cz',
    'abc\x1b[2DX',
    'abc\x1b[Hhome',
    '\x1b[3;10fX',
    'abcdefgh\x1b[4D\x1b[KZ',
    'abcdefgh\x1b[4D\x1b[2KZ',
    'one\r\ntwo\x1b[3Jfresh',
    '❯ ' + 'a' * 120,
    '\x1b]8;;https://example.invalid\x1b\\link\x1b]8;;\x07',
    'older value\rnew',
    'a\tb',
    'abc\b\bX',
    '\x1b[999;999Hxy',
    usage + '\r\nCurrent week (Sonnet only)\r\n88% used',
]
assert len(captures) == 30
rng = random.Random(0x5C4EE1)
# Realistic viewport redraws: cursor positioning, line erasure, styles,
# replacing quotas, partial erase, alternate screen, and scrolling.
for _ in range(300 - len(captures)):
    a, b, c, d = (rng.randrange(101) for _ in range(4))
    pre = rng.choice(['', '\x1b[2J\x1b[H', '\x1b[?1049h', '\x1b[?25l'])
    style = rng.choice(['', '\x1b[1m', '\x1b[32m'])
    initial = f'Current session\r\n{a}% used\r\nCurrent week (all models)\r\n{b}% used'
    session = f'\x1b[2;1H\x1b[2K{style}{c}% used\x1b[0m'
    week = f'\x1b[4;1H\x1b[2K{d}% used'
    post = rng.choice(['', '\x1b[?25h', '\x1b[8;1H\x1b[J', '\r\nExtra usage\r\n7% used'])
    captures.append(pre + initial + session + week + post)
namespace['captures'] = captures
exec(compile(suffix, str(__file__), 'exec'), namespace)
