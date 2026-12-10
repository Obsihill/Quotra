using System.Reflection;
using System.Text.Json;
using Quotra.WinUI.Services;

// Links the unchanged pinned source; no provider instance, HTTP, vault or key.
// Mirror FetchWithKeyAsync's JSON selection and its schema-error catch; the
// actual ParseWindow method is invoked on synthetic in-memory documents.
var parse = typeof(OpenCodeUsageSource).GetMethod("ParseWindow", BindingFlags.NonPublic | BindingFlags.Static)!;
using var reader = new StreamReader(typeof(OpenCodeUsageSource).Assembly.GetManifestResourceStream("cases")!);
int count = 0;
while (reader.ReadLine() is { } line) {
    var fields = line.Split('\t');
    if (fields.Length != 3) throw new InvalidOperationException("bad fixture");
    string actual;
    try {
        using var document = JsonDocument.Parse(fields[1]);
        var usage = document.RootElement.GetProperty("usage");
        WindowUsage? window;
        try { window = (WindowUsage?)parse.Invoke(null, [usage, "monthly"]); }
        catch (TargetInvocationException ex) when (ex.InnerException is ArgumentOutOfRangeException or OverflowException) { throw ex.InnerException!; }
        if (window is null) actual = "missing";
        else {
            if (window.Value.Used != 0.3) throw new InvalidOperationException($"{fields[0]}: wrong used");
            actual = "ok:" + (window.Value.ResetsAt?.ToUnixTimeMilliseconds().ToString() ?? "null");
        }
    }
    catch (Exception ex) when (ex is JsonException or KeyNotFoundException or ArgumentOutOfRangeException or OverflowException) { actual = "schema"; }
    if (actual != fields[2]) throw new InvalidOperationException($"{fields[0]}: actual={actual}, expected={fields[2]}");
    Console.WriteLine($"{fields[0]}: {actual}");
    count++;
}
Console.WriteLine($"PASS: {count} synthetic OpenCode reset cases");
