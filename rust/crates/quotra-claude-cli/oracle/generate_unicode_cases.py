"""Generate synthetic percentage Unicode cases using the pinned C# parser.

Uses the same pinned-source verification and isolated offline compiler setup as
oracle/generate.py. No subprocess other than the compiler and oracle is run.
"""
from pathlib import Path

base = Path(__file__).with_name('generate.py').read_text(encoding='utf-8')
prefix = base[:base.index('rng = random.Random')]
suffix = base[base.index('# Use an isolated dotnet home'):]
suffix = suffix.replace('len(captures) == 600', 'len(captures) == 168')
suffix = suffix.replace("tests/oracle_usage.json", "tests/oracle_unicode.json")

# Adjacent characters probe numeric-prefix and word-boundary differences.
# Vary each section independently and retain baseline/malformed controls.
prefixes = ['', ' ', 'a', '²', '½', 'Ⅳ', '四', '١', '０', '𝟙', '.', '+', '-', '1', '🄀', '⁰', '𝟘', '⑴']
suffixes = ['', ' ', '!', 'a', '_', '²', '½', 'Ⅳ', '四', '١', '０', '𝟙', '\u0301', '\u200c', '\u200d', '\u00b7', '\u203f', '\u093e']
captures = []
for side in ('session', 'weekly'):
    for before in prefixes:
        for kind in ('used', 'remaining'):
            value = before + '12% ' + kind
            session, weekly = (value, '42% used') if side == 'session' else ('17% used', value)
            captures.append('Current session\n' + session + '\nCurrent week (all models)\n' + weekly)
    for after in suffixes:
        for kind in ('used', 'remaining'):
            value = '12% ' + kind + after
            session, weekly = (value, '42% used') if side == 'session' else ('17% used', value)
            captures.append('Current session\n' + session + '\nCurrent week (all models)\n' + weekly)
    for kind in ('used', 'USED', 'uſed', 'UſED', 'UſeD', 'remaining', 'REMAINING', 'remaınıng', 'remaİning', 'remaInIng', 'uſeDxyz', 'used¹'):
        value = '12% ' + kind
        session, weekly = (value, '42% used') if side == 'session' else ('17% used', value)
        captures.append('Current session\n' + session + '\nCurrent week (all models)\n' + weekly)

# The shared compiler script expects these globals. It writes only its selected
# fixture and temporary files, and never launches Claude or uses a real home.
namespace = {'__file__': __file__, 'captures': captures}
exec(compile(prefix, str(__file__), 'exec'), namespace)
exec(compile(suffix, str(__file__), 'exec'), namespace)
