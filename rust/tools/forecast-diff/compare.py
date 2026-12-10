"""Compare the original C# forecast and Rust port over deterministic cases.

Requires dotnet SDK 10+, Rust and Python. Run: python rust/tools/forecast-diff/compare.py
"""
import json, random, subprocess, math, sys, pathlib
random.seed(14205)
base=pathlib.Path(__file__).parent
subprocess.run(['dotnet','build',str(base/'oracle'/'oracle.csproj'),'-o',str(base/'oracle'/'out')],check=True)
subprocess.run(['cargo','build','--manifest-path',str(base/'rust'/'Cargo.toml')],check=True)
cases=[]
for _ in range(10000):
    n=random.randrange(0,30)
    t=random.randint(-15000,-8000)
    used=random.uniform(0,0.8)
    points=[]
    for j in range(n):
        t += random.choice([0,30,60,600,600,600,900,3600])
        used=max(0,min(1,used+random.uniform(-0.08,0.1)))
        points.append([t, used])
    random.shuffle(points)
    cases.append({'points':points,'used':random.uniform(-0.2,1.2),'reset':random.choice([None,random.randrange(-1000,500000)])})
blob=''.join(json.dumps(c,separators=(',',':'))+'\n' for c in cases)
def run(cmd):
    p=subprocess.run(cmd,input=blob,text=True,encoding='utf-8',capture_output=True,check=True)
    rows=[json.loads(x) for x in p.stdout.splitlines()]
    assert len(rows)==len(cases), (len(rows),len(cases),p.stderr)
    return rows
original=run(['dotnet',str(base/'oracle'/'out'/'oracle.dll')])
exe='quotra-diff.exe' if sys.platform=='win32' else 'quotra-diff'
rust=run([str(base/'rust'/'target'/'debug'/exe)])
mismatches=[]
for i,(a,b) in enumerate(zip(original,rust)):
    errors={}
    for k in a:
        if k in ('rate','span','left') and a[k] is not None and b[k] is not None:
            if not math.isclose(a[k],b[k],rel_tol=1e-10,abs_tol=1.1e-6): errors[k]=[a[k],b[k]]
        elif a[k]!=b[k]: errors[k]=[a[k],b[k]]
    if errors: mismatches.append({'case':i,'errors':errors,'input':cases[i]})
print(json.dumps({'cases':len(cases),'mismatch_count':len(mismatches),'first_10':mismatches[:10]},ensure_ascii=False,indent=2))
if mismatches: sys.exit(1)
