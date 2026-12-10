"""Generate synthetic reset-time results from the pinned C# parser, offline.

Requires local .NET SDK 11.0.100 and its reference pack. Only the compiler and
in-memory oracle are started; nothing invokes Claude or reads user data.
All build/home files are isolated under TMPDIR, with no package sources.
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
source = repo / "src/Quotra.WinUI/Services/ClaudeCliUsageProbe.cs"
data = source.read_bytes().replace(b"\r\n", b"\n")
blob = hashlib.sha1(b"blob " + str(len(data)).encode() + b"\0" + data).hexdigest()
if blob != "26a5d13fda38b433d4d8cbf990f12d6f485b283d":
    raise SystemExit("C# source does not match the pinned blob")
text = data.decode("utf-8-sig")
regexes = text[text.index("    private static readonly Regex PercentRegex"):text.index("    public async Task<ClaudeCliUsageResult?>")]
methods = text[text.index("    internal static bool TryParseUsageCapture"):text.index("    private static string? ReadString")]
header = '''using System;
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
            weekly_ticks = s?.Primary.ResetsAt?.UtcTicks - DateTimeOffset.UnixEpoch.UtcTicks,
            session_ticks = s?.Secondary.ResetsAt?.UtcTicks - DateTimeOffset.UnixEpoch.UtcTicks };
    });
    Console.Write(JsonSerializer.Serialize(results));
}
}
'''
# Every item goes through both windows with percentages and surrounding sections.
resets = [
    "2026-10-15T12:00:00Z", "2026-10-15T12:00Z",
    "2026-10-15T14:00:00+02:00", "2026-10-15T05:00:00-07:00",
    "2026-10-15T12:00:00+14:00", "2026-10-15T12:00:00-14:00",
    "2026-10-15T12:00:00+14:01", "2026-10-15T12:00:00-14:01",
    "2026-10-15T12:00:00+15:00", "2026-10-15T12:00:00-15:00",
    "2026-10-15T12:00:00+23:59", "2026-10-15T12:00:00+24:00",
    "2026-10-15T12:00:00+01:60", "2026-02-29T12:00:00Z",
    "2024-02-29T12:00:00Z", "2026-10-15T23:59:60Z",
    "2026-10-15T12:00:00.1Z", "2026-10-15T12:00:00.1234567Z",
    "2026-10-15T12:00:00.12345674Z", "2026-10-15T12:00:00.12345675Z",
    "2026-10-15T12:00:00.99999999Z", "2026-10-15T12:00:00.123456789123Z",
    "2026-10-15T12:00:00.12345665Z", "2026-10-15T12:00:00.12345665001Z",
    "2026-10-15T12:00:00.00000005Z", "2026-10-15T12:00:00.00000015Z",
    "1969-12-31T23:59:59.12345675Z",
    "0001-01-01T00:00:00+14:00", "9999-12-31T23:59:59-14:00",
    "9999-12-31T23:59:59.99999999Z", "0001-01-01T00:00:00Z",
    "2026-10-15T12:00:00Z 2026-10-15T14:00:00+02:00",
    "2026-10-15T12:00:00.12345674Z 2026-10-15T12:00:00.12345670Z",
    "2026-10-15T12:00:00.12345675Z 2026-10-15T12:00:00.12345680Z",
    "2026-10-15T12:00:00.12345674Z 2026-10-15T12:00:00.12345675Z",
    "2026-10-15T12:00:00Z 2026-10-16T12:00:00Z",
    "2026-10-15T12:00:00Z 2026-10-15T12:00:00+15:00",
    "tomorrow", "2026-10-15T12:00:00z",
]
captures = []
for reset in resets:
    for section in ("session", "weekly"):
        session_reset = reset if section == "session" else "2026-10-15T18:00:00Z"
        weekly_reset = reset if section == "weekly" else "2026-10-19T00:00:00Z"
        captures.append("Claude Code · synthetic\r\nCurrent session\r\n17% used\r\nResets " + session_reset
                        + "\r\nCurrent week (all models)\r\n42% used\r\nResets " + weekly_reset
                        + "\r\nCurrent week (Sonnet only)\r\n80% used\r\nExtra usage\r\n99% used")

# Seeded cross-product stresses independent windows, boundary offsets, UTC date
# rollover, invalid dates, and long fractional precision without user data.
rng = random.Random(0xC1A0DE)
dates = ["2026-10-15T12:00", "2026-12-31T23:59", "2024-02-29T00:00",
         "2026-02-29T12:00", "0001-01-01T00:00", "9999-12-31T23:59"]
zones = ["Z", "+00:00", "-00:00", "+02:00", "-07:30", "+13:59", "-13:59",
         "+14:00", "-14:00", "+14:01", "-14:01", "+15:00", "+23:59"]
def timestamp():
    date = rng.choice(dates)
    second = rng.choice(["", ":00", ":01", ":59", ":60"])
    fraction = ""
    if second:
        digits = rng.choice([0, 1, 2, 6, 7, 8, 9, 12, 20])
        if digits:
            fraction = "." + "".join(str(rng.randrange(10)) for _ in range(digits))
    return date + second + fraction + rng.choice(zones)
for _ in range(512):
    a, b = timestamp(), timestamp()
    if rng.randrange(6) == 0:
        b += " " + (b if rng.randrange(2) else timestamp())
    captures.append("Claude Code · synthetic\nCurrent session\n17% used\nResets " + a
                    + "\nCurrent week (all models)\n58% remaining\nResets " + b
                    + "\nExtra usage\n99% used")
# More exact-half tick boundaries expose binary-double accumulation and
# ties-to-even differences that decimal half-up rounding misses.
for _ in range(512):
    digits = f"{rng.randrange(10_000_000):07d}5" + rng.choice(["", "0", "0000", "0001"])
    stamp = "2026-10-15T12:00:00." + digits + rng.choice(["Z", "+02:00", "-07:30"])
    captures.append("Current session\n17% used\nResets " + stamp
                    + "\nCurrent week (all models)\n42% used\nResets " + stamp)

dotnet = shutil.which("dotnet")
if not dotnet:
    raise SystemExit("dotnet not found")
dotnet = Path(dotnet).resolve()
root = dotnet.parent
compiler = root / "sdk/11.0.100/Roslyn/bincore/csc.dll"
refs = sorted((root / "packs/Microsoft.NETCore.App.Ref/11.0.0/ref/net11.0").glob("*.dll"))
if not compiler.is_file() or not refs:
    raise SystemExit("Local .NET 11 SDK/reference pack not installed")
scratch = os.environ.get("TMPDIR")
if not scratch or not Path(scratch).is_dir():
    raise SystemExit("TMPDIR must name an existing isolated scratch directory")
with tempfile.TemporaryDirectory(prefix="quotra-cli-reset-oracle-", dir=scratch) as work:
    work = Path(work)
    (work / "NuGet.Config").write_text('<configuration><packageSources><clear /></packageSources></configuration>', encoding="utf-8")
    (work / "Oracle.cs").write_text(header + regexes + methods + main, encoding="utf-8")
    system = Path(os.environ.get("SystemRoot", r"C:\Windows"))
    env = {"SystemRoot": str(system), "WINDIR": str(system), "PATH": str(root) + os.pathsep + str(system / "System32"),
           "DOTNET_ROOT": str(root), "DOTNET_CLI_HOME": str(work), "HOME": str(work), "USERPROFILE": str(work),
           "APPDATA": str(work), "LOCALAPPDATA": str(work), "TEMP": str(work), "TMP": str(work),
           "NUGET_PACKAGES": str(work / "packages"), "ProgramData": str(work), "ALLUSERSPROFILE": str(work),
           "ProgramFiles": str(root.parent), "ProgramW6432": str(root.parent), "ProgramFiles(x86)": str(work),
           "CommonProgramFiles": str(work), "CommonProgramFiles(x86)": str(work),
           "HOMEDRIVE": work.drive, "HOMEPATH": str(work)[len(work.drive):],
           "USERDOMAIN": "fixture", "USERNAME": "fixture", "DOTNET_GENERATE_ASPNET_CERTIFICATE": "false",
           "DOTNET_ADD_GLOBAL_TOOLS_TO_PATH": "false", "DOTNET_CLI_TELEMETRY_OPTOUT": "true",
           "DOTNET_CLI_WORKLOAD_UPDATE_NOTIFY_DISABLE": "true", "DOTNET_NOLOGO": "1", "DOTNET_MULTILEVEL_LOOKUP": "0"}
    dll = work / "Oracle.dll"
    args = ["-nologo", "-target:exe", "-nullable:enable", "-out:" + str(dll)]
    args += ["-r:" + str(ref) for ref in refs]
    args += [str(work / "Oracle.cs")]
    flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
    subprocess.run([str(dotnet), "exec", str(compiler), *args], cwd=work, env=env, check=True, creationflags=flags)
    (work / "Oracle.runtimeconfig.json").write_text(json.dumps({"runtimeOptions": {"tfm": "net11.0", "framework": {"name": "Microsoft.NETCore.App", "version": "11.0.0"}}}), encoding="utf-8")
    result = subprocess.run([str(dotnet), str(dll)], input=json.dumps(captures), stdout=subprocess.PIPE,
                            text=True, cwd=work, env=env, check=True, creationflags=flags)
    output = json.loads(result.stdout)
    if len(output) != len(captures):
        raise SystemExit("Oracle returned an unexpected result count")
    (crate / "tests/oracle_resets.json").write_text(json.dumps(output, ensure_ascii=True, separators=(",", ":")) + "\n", encoding="utf-8")
    print(f"Wrote {len(output)} pinned C# synthetic reset cases; accepted={sum(x['accepted'] for x in output)}")
