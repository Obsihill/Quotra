using System.Reflection;
using System.Text.Json;
using Quotra.WinUI.Services;

// Invoke the actual private parser linked from pinned commit 814159d5bcfa8dcd9de1b0733b8f501fb5d5dc68.
// Only synthetic JSON is supplied; no provider instance, credentials or HTTP calls.
var parse = typeof(CommandCodeUsageSource).GetMethod("ParseUsage", BindingFlags.NonPublic | BindingFlags.Static)!;
(string Token, long? Milliseconds)[] cases = [
    ("0", null), ("1", 1_000),
    ("253402300799", 253_402_300_799_000), ("253402300800", null),
    ("999999999999", null), ("1000000000000", 1_000_000_000_000),
    ("253402300799999", 253_402_300_799_999), ("253402300800000", null),
    ("9223372036854775807", null), ("1.0", null), ("null", null)
];
foreach (var (token, expected) in cases) {
    using var credits = JsonDocument.Parse("{\"data\":{\"credits\":{\"monthlyCredits\":60},\"windowLimits\":{\"fiveHour\":{\"used\":2,\"cap\":10,\"resetAt\":" + token + "}}}}");
    using var sub = JsonDocument.Parse("{\"data\":{\"planId\":\"individual-pro-v1\",\"status\":\"active\",\"currentPeriodEnd\":" + token + "}}");
    var snapshot = (ProviderSnapshot)parse.Invoke(null, [credits.RootElement, sub.RootElement, "SYNTHETIC"])!;
    long? primary = snapshot.Primary?.ResetsAt?.ToUnixTimeMilliseconds();
    long? secondary = snapshot.Secondary?.ResetsAt?.ToUnixTimeMilliseconds();
    if (snapshot.Primary?.Used != 0.25 || snapshot.Secondary?.Used != 0.2 || primary != expected || secondary != expected)
        throw new InvalidOperationException($"{token}: primary={primary}, secondary={secondary}, expected={expected}");
    Console.WriteLine($"{token}: primary={primary?.ToString() ?? "null"}, secondary={secondary?.ToString() ?? "null"}");
}
Console.WriteLine($"PASS: {cases.Length} cases, {cases.Length * 2} windows");
