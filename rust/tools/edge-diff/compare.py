"""Compare original C# edge gesture logic with Rust, with synthetic input only."""
import hashlib
import json
import os
from pathlib import Path
import random
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
SOURCE = ROOT / 'src/Quotra.WinUI/Interop/EdgeWatcher.cs'
PIN = '814159d5bcfa8dcd9de1b0733b8f501fb5d5dc68'
SCRATCH = Path(os.environ['TMPDIR'])


def run(cmd, **kwargs):
    return subprocess.run([str(x) for x in cmd], check=True, **kwargs)


def main():
    original = SOURCE.read_bytes()
    pinned = run(['git', '-C', ROOT, 'show', f'{PIN}:src/Quotra.WinUI/Interop/EdgeWatcher.cs'], capture_output=True).stdout
    if original.replace(b'\r\n', b'\n') != pinned.replace(b'\r\n', b'\n'):
        raise RuntimeError('C# source differs from pinned reference beyond line endings')
    source = pinned.decode('utf-8-sig')
    if source.count('DateTimeOffset.Now') != 1:
        raise RuntimeError('unexpected C# clock source')
    source = source.replace('DateTimeOffset.Now', 'TestClock.Now')
    with tempfile.TemporaryDirectory(prefix='quotra-edge-diff-', dir=SCRATCH) as directory:
        work = Path(directory)
        (work / 'EdgeWatcher.cs').write_text(source, encoding='utf-8')
        (work / 'Oracle.cs').write_bytes((HERE / 'Oracle.cs').read_bytes())
        (work / 'oracle.csproj').write_text('<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net10.0</TargetFramework><Nullable>enable</Nullable><ImplicitUsings>enable</ImplicitUsings></PropertyGroup></Project>', encoding='utf-8')
        (work / 'NuGet.Config').write_text('<?xml version="1.0" encoding="utf-8"?><configuration><packageSources><clear /></packageSources></configuration>', encoding='utf-8')
        env = os.environ.copy()
        env.update({'DOTNET_CLI_HOME': str(work / 'home'), 'DOTNET_GENERATE_ASPNET_CERTIFICATE': 'false', 'DOTNET_ADD_GLOBAL_TOOLS_TO_PATH': 'false', 'DOTNET_CLI_WORKLOAD_UPDATE_NOTIFY_DISABLE': 'true', 'DOTNET_SDK_VULNERABILITY_CHECK_DISABLE': 'true', 'DOTNET_NOLOGO': '1', 'DOTNET_CLI_TELEMETRY_OPTOUT': '1', 'NUGET_PACKAGES': str(work / 'nuget'), 'TEMP': str(work), 'TMP': str(work)})
        run(['dotnet', 'build', work / 'oracle.csproj', '--configfile', work / 'NuGet.Config', '-o', work / 'out', '--nologo'], env=env)
        exe = work / ('edge-diff.exe' if os.name == 'nt' else 'edge-diff')
        run(['rustc', '--edition=2021', '-O', HERE / 'src/main.rs', '-o', exe], env=env)
        rng = random.Random(14205)
        ops = []
        now = 0
        for block in range(500):
            top = rng.choice([-1800, -900, 0, 300, 1080])
            x = rng.randrange(-2000, 2000)
            ops.append('R')
            # Force a valid shake and test both strict rearm boundaries.
            for dx, dy, dt in [(0, 0, 0), (40, 0, 100), (0, 0, 100), (40, 0, 100), (0, 54, 100), (0, 55, 100)]:
                now += dt
                ops.append(f'{x + dx} {top + dy} {top} {now}')
            for _ in range(200):
                now += rng.choice([0, 1, 45, 100, 999, 1000, 1001])
                if rng.randrange(20) == 0:
                    top = rng.choice([-1800, -900, 0, 300, 1080])
                x += rng.choice([-80, -41, -40, -39, -1, 0, 1, 39, 40, 41, 80])
                y = top + rng.choice([-2, -1, 0, 6, 27, 28, 29, 54, 55])
                ops.append(f'{x} {y} {top} {now}')
        payload = '\n'.join(ops) + '\n'
        def execute(cmd):
            result = run(cmd, input=payload, text=True, encoding='utf-8', capture_output=True, env=env)
            rows = result.stdout.splitlines()
            if len(rows) != len(ops):
                raise RuntimeError(f'wrong output line count {len(rows)} != {len(ops)}: {result.stderr}')
            return rows
        cs = execute(['dotnet', work / 'out/oracle.dll'])
        rs = execute([exe])
        differences = [i for i, (a, b) in enumerate(zip(cs, rs)) if a != b]
        fired = cs.count('1')
        if fired < 500:
            raise RuntimeError(f'fixtures did not exercise enough triggers: {fired}')
        summary = {'source_commit': PIN, 'source_sha256': hashlib.sha256(original).hexdigest(), 'seed': 14205, 'operations': len(ops), 'synthetic_triggers': fired, 'mismatch_count': len(differences), 'first_5': [{'index': i, 'input_context': ops[max(0, i-5):i+1], 'csharp': cs[i], 'rust': rs[i]} for i in differences[:5]]}
        print(json.dumps(summary, indent=2))
        if differences:
            raise SystemExit(1)


if __name__ == '__main__':
    main()
