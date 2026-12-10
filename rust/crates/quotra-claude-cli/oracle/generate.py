"""Regenerate a synthetic usage corpus from the pinned original C# parser.
Only run in this crate; requires the repository at its pinned revision and .NET SDK.
No CLI, user credentials, settings, network, or user home are inspected.
"""
import hashlib
import json
import os
from pathlib import Path
import random
import shutil
import subprocess
import tempfile

crate = Path(__file__).resolve().parent.parent
repo = crate.parent.parent.parent
source = repo / 'src/Quotra.WinUI/Services/ClaudeCliUsageProbe.cs'
data = source.read_bytes().replace(b'\r\n', b'\n')
blob = hashlib.sha1(b'blob ' + str(len(data)).encode() + b'\0' + data).hexdigest()
if blob != '26a5d13fda38b433d4d8cbf990f12d6f485b283d':
    raise SystemExit('Original C# source does not match the pinned git blob')
text = data.decode('utf-8-sig')
regexes = text[text.index('    private static readonly Regex PercentRegex'):text.index('    public async Task<ClaudeCliUsageResult?>')]
methods = text[text.index('    internal static bool TryParseUsageCapture'):text.index('    private static string? ReadString')]
header = '''using System;
using System.IO;
using System.Linq;
using System.Collections.Generic;
using System.Globalization;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;
record WindowUsage(double Used, DateTimeOffset? ResetsAt);
record ProviderSnapshot(WindowUsage Primary, WindowUsage Secondary, string Plan, string Note, string HistoryKey, string PrimaryLabel, string SecondaryLabel, DateTimeOffset CapturedAt);
class Program {
'''
main = '''
static void Main() {
    var captures = JsonSerializer.Deserialize<string[]>(Console.In.ReadToEnd())!;
    var now = DateTimeOffset.Parse("2026-10-15T12:00:00Z", CultureInfo.InvariantCulture);
    var results = captures.Select(c => {
        bool ok = TryParseUsageCapture(c, now, out var s);
        return new { capture = c, accepted = ok, weekly = s?.Primary.Used, session = s?.Secondary.Used,
            weekly_reset = s?.Primary.ResetsAt?.ToUnixTimeSeconds(), session_reset = s?.Secondary.ResetsAt?.ToUnixTimeSeconds() };
    });
    Console.Write(JsonSerializer.Serialize(results));
}
}
'''
# Build entirely in an isolated scratch home; never write compiler output to
# the source tree or use the real user's .NET/NuGet directories.
scratch = os.environ.get('TMPDIR')
if not scratch or not Path(scratch).is_dir():
    raise SystemExit('TMPDIR must name an existing isolated scratch directory')
temporary = tempfile.TemporaryDirectory(prefix='quotra-cli-usage-oracle-', dir=scratch)
isolated = Path(temporary.name)
(isolated / 'NuGet.Config').write_text('<configuration><packageSources><clear /></packageSources></configuration>', encoding='utf-8')
program = isolated / 'Program.cs'
program.write_text(header + regexes + methods + main, encoding='utf-8')
rng = random.Random(0xC1A0DE)
values = ['0% used', '100% remaining', '42% used', '12.34% used', '80% remaining', '101% used', '-1% used', '12% used 20% remaining', '???% used', '40%', '12% used of 50%', '1.234% used', '1000% used']
resets = ['', '\nResets 2026-10-15T12:00:00Z', '\nResets 2026-10-15T14:00+02:00', '\nResets tomorrow', '\n2026-10-15T12:00Z 2026-10-16T12:00Z']
extras = ['', '\nExtra usage\n99% used', '\nCurrent week (Sonnet only)\n88% used', '\nUsage insights\n75% remaining', '\n\x1b[31m', '\n\x1b]8;;unfinished']
captures = []
for _ in range(600):
    a, b = rng.choice(values), rng.choice(values)
    x, y = rng.choice(resets), rng.choice(resets)
    text = 'Current session\n' + a + x + '\nCurrent week (all models)\n' + b + y + rng.choice(extras)
    if rng.randrange(5) == 0: text = '\x1b[32m' + text + '\x1b[0m'
    captures.append(text)
# Use an isolated dotnet home, empty NuGet sources, and an explicit SDK binary.
dotnet = shutil.which('dotnet')
if not dotnet: raise SystemExit('dotnet not found')
dotnet = str(Path(dotnet).resolve())
system_root = os.environ.get('SystemRoot', r'C:\Windows')
env = {'SystemRoot': system_root, 'WINDIR': system_root, 'PATH': str(Path(dotnet).parent) + os.pathsep + str(Path(system_root) / 'System32'),
       'DOTNET_ROOT': str(Path(dotnet).parent), 'DOTNET_CLI_HOME': str(isolated),
       'HOME': str(isolated), 'USERPROFILE': str(isolated), 'APPDATA': str(isolated), 'LOCALAPPDATA': str(isolated),
       'TEMP': str(isolated), 'TMP': str(isolated), 'NUGET_PACKAGES': str(isolated / 'packages'),
       'ProgramData': str(isolated), 'ALLUSERSPROFILE': str(isolated),
       'ProgramFiles': str(Path(dotnet).parent.parent), 'ProgramFiles(x86)': str(isolated),
       'ProgramW6432': str(Path(dotnet).parent.parent), 'CommonProgramFiles': str(isolated),
       'CommonProgramFiles(x86)': str(isolated), 'HOMEDRIVE': isolated.drive, 'HOMEPATH': str(isolated)[len(isolated.drive):],
       'USERDOMAIN': 'fixture', 'USERNAME': 'fixture',
       'DOTNET_GENERATE_ASPNET_CERTIFICATE': 'false', 'DOTNET_ADD_GLOBAL_TOOLS_TO_PATH': 'false',
       'DOTNET_CLI_TELEMETRY_OPTOUT': 'true', 'DOTNET_CLI_WORKLOAD_UPDATE_NOTIFY_DISABLE': 'true',
       'DOTNET_MULTILEVEL_LOOKUP': '0', 'DOTNET_NOLOGO': '1'}
# Compile directly with local SDK reference assemblies: no NuGet or restore.
root = Path(dotnet).parent
compiler = root / 'sdk/11.0.100/Roslyn/bincore/csc.dll'
refs = sorted((root / 'packs/Microsoft.NETCore.App.Ref/11.0.0/ref/net11.0').glob('*.dll'))
if not compiler.is_file() or not refs:
    raise SystemExit('Local .NET 11 SDK/reference pack not installed')
out = isolated
dll = out / 'Oracle.dll'
args = ['-nologo', '-target:exe', '-nullable:enable', '-out:' + str(dll)]
args += ['-r:' + str(ref) for ref in refs]
args += [str(program)]
flags = getattr(subprocess, 'CREATE_NO_WINDOW', 0)
subprocess.run([dotnet, 'exec', str(compiler), *args], cwd=isolated, env=env, check=True, creationflags=flags)
(out / 'Oracle.runtimeconfig.json').write_text(json.dumps({'runtimeOptions': {'tfm':'net11.0', 'framework': {'name':'Microsoft.NETCore.App', 'version':'11.0.0'}}}), encoding='utf-8')
p = subprocess.run([dotnet, str(dll)], input=json.dumps(captures), stdout=subprocess.PIPE, text=True, cwd=isolated, env=env, check=True, creationflags=flags)
results = json.loads(p.stdout)
assert len(results) == len(captures) == 600
(crate / 'tests/oracle_usage.json').write_text(json.dumps(results, ensure_ascii=True, separators=(',', ':')) + '\n', encoding='utf-8')
print('Wrote', len(results), 'original C# usage-parser outcomes')
temporary.cleanup()
