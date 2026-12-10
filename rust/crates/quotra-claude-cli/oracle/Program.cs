using System;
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
    private static readonly Regex PercentRegex = new(
        @"(?<![\d.+-])(?<value>\d{1,3}(?:\.\d{1,2})?)\s*%\s*(?<kind>used|remaining)\b",
        RegexOptions.IgnoreCase | RegexOptions.CultureInvariant | RegexOptions.Compiled);
    private static readonly Regex IsoResetRegex = new(
        @"\b\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:\d{2})\b",
        RegexOptions.CultureInvariant | RegexOptions.Compiled);

    internal static bool TryParseUsageCapture(string capture, DateTimeOffset capturedAt, out ProviderSnapshot? snapshot)
    {
        snapshot = null;
        if (HasIncompleteAnsi(capture)) return false;
        string text = StripAnsi(capture);
        string[] lines = text.Split('\n');
        var sessionSections = FindSections(lines, IsSessionHeader);
        var weeklySections = FindSections(lines, IsAllModelsHeader);
        if (sessionSections.Count != 1 || weeklySections.Count != 1 || sessionSections[0] >= weeklySections[0]) return false;

        if (!TryParseSection(lines, sessionSections[0], out WindowUsage? session)
            || !TryParseSection(lines, weeklySections[0], out WindowUsage? weekly)) return false;

        snapshot = new ProviderSnapshot(
            Primary: weekly,
            Secondary: session,
            Plan: "Claude Code 구독",
            Note: "Claude Code CLI /usage에서 조회",
            HistoryKey: "claude-cli",
            PrimaryLabel: "주간",
            SecondaryLabel: "5시간",
            CapturedAt: capturedAt);
        return true;
    }

    private static bool HasIncompleteAnsi(string input)
    {
        for (int index = 0; index < input.Length; index++)
        {
            if (input[index] != '\x1b') continue;
            if (index + 1 >= input.Length) return true;
            char kind = input[++index];
            if (kind == '[')
            {
                while (index + 1 < input.Length && !(input[index + 1] >= '@' && input[index + 1] <= '~')) index++;
                if (index + 1 >= input.Length) return true;
                index++;
            }
            else if (kind == ']')
            {
                while (index + 1 < input.Length && input[index + 1] != '\a'
                    && !(input[index + 1] == '\x1b' && index + 2 < input.Length && input[index + 2] == '\\')) index++;
                if (index + 1 >= input.Length) return true;
                if (input[index + 1] == '\x1b') index += 2;
                else index++;
            }
        }
        return false;
    }

    private static List<int> FindSections(string[] lines, Func<string, bool> matches)
    {
        var result = new List<int>();
        for (int i = 0; i < lines.Length; i++)
            if (matches(NormalizeLine(lines[i]))) result.Add(i);
        return result;
    }

    private static bool TryParseSection(string[] lines, int start, out WindowUsage? usage)
    {
        usage = null;
        var percentages = new List<(double Value, string Kind)>();
        var resets = new HashSet<DateTimeOffset>();
        for (int index = start + 1; index < lines.Length && index <= start + 18; index++)
        {
            string line = NormalizeLine(lines[index]);
            if (IsAnyUsageHeader(line)) break;
            MatchCollection matches = PercentRegex.Matches(line);
            if (line.Count(c => c == '%') != matches.Count) return false;
            foreach (Match match in matches)
            {
                if (!double.TryParse(match.Groups["value"].Value, NumberStyles.AllowDecimalPoint,
                        CultureInfo.InvariantCulture, out double value) || !double.IsFinite(value) || value is < 0 or > 100)
                    return false;
                percentages.Add((value, match.Groups["kind"].Value));
            }
            MatchCollection resetMatches = IsoResetRegex.Matches(line);
            foreach (Match match in resetMatches)
                if (DateTimeOffset.TryParse(match.Value, CultureInfo.InvariantCulture, DateTimeStyles.RoundtripKind, out DateTimeOffset reset))
                    resets.Add(reset.ToUniversalTime());
        }

        if (percentages.Count != 1) return false;
        (double percent, string kind) = percentages[0];
        double used = kind.Equals("remaining", StringComparison.OrdinalIgnoreCase) ? 100 - percent : percent;
        DateTimeOffset? resetAt = resets.Count == 1 ? resets.Single() : null;
        usage = new WindowUsage(used / 100d, resetAt);
        return true;
    }

    private static bool IsSessionHeader(string line) => line.Equals("Current session", StringComparison.OrdinalIgnoreCase);
    private static bool IsAllModelsHeader(string line) =>
        line.Equals("Current week (all models)", StringComparison.OrdinalIgnoreCase);

    private static bool IsAnyUsageHeader(string line) =>
        IsSessionHeader(line) || line.StartsWith("Current week", StringComparison.OrdinalIgnoreCase)
        || line.StartsWith("Current month", StringComparison.OrdinalIgnoreCase)
        || line.StartsWith("Weekly limits", StringComparison.OrdinalIgnoreCase)
        || line.StartsWith("Extra usage", StringComparison.OrdinalIgnoreCase)
        || line.StartsWith("Usage credits", StringComparison.OrdinalIgnoreCase)
        || line.StartsWith("Usage insights", StringComparison.OrdinalIgnoreCase)
        || line.Equals("Insights", StringComparison.OrdinalIgnoreCase)
        || line.StartsWith("What's contributing", StringComparison.OrdinalIgnoreCase)
        || line.StartsWith("What’s contributing", StringComparison.OrdinalIgnoreCase)
        || line.StartsWith("Usage by model", StringComparison.OrdinalIgnoreCase);

    private static string NormalizeLine(string line) => Regex.Replace(line, @"\s+", " ", RegexOptions.CultureInvariant).Trim();

    private static string StripAnsi(string input)
    {
        var result = new StringBuilder(input.Length);
        for (int i = 0; i < input.Length; i++)
        {
            char ch = input[i];
            if (ch == '\x1b')
            {
                if (++i >= input.Length) break;
                if (input[i] == '[')
                {
                    while (i + 1 < input.Length && !(input[i + 1] >= '@' && input[i + 1] <= '~')) i++;
                    if (i + 1 < input.Length) i++;
                }
                else if (input[i] == ']')
                {
                    while (i + 1 < input.Length && input[i + 1] != '\a' && input[i + 1] != '\x1b') i++;
                    if (i + 1 < input.Length && input[i + 1] == '\x1b' && i + 2 < input.Length && input[i + 2] == '\\') i += 2;
                    else if (i + 1 < input.Length) i++;
                }
                continue;
            }
            if (ch == '\r')
            {
                result.Append('\n');
                if (i + 1 < input.Length && input[i + 1] == '\n') i++;
                continue;
            }
            if (ch == '\n' || ch == '\t' || ch >= ' ') result.Append(ch);
        }
        return result.ToString();
    }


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
