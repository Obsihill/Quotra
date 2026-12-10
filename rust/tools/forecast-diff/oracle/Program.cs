using System.Text.Json;
using Quotra.Forecast;
using System.Globalization;
CultureInfo.CurrentCulture = CultureInfo.InvariantCulture;
string? s;
while ((s = Console.ReadLine()) != null) {
    var q = JsonDocument.Parse(s).RootElement;
    var now = DateTimeOffset.FromUnixTimeSeconds(1800000000);
    var pts = q.GetProperty("points").EnumerateArray().Select(p => new UsagePoint(now.AddSeconds(p[0].GetInt64()), p[1].GetDouble())).ToArray();
    var reset = q.TryGetProperty("reset", out var r) && r.ValueKind != JsonValueKind.Null ? (DateTimeOffset?)now.AddSeconds(r.GetInt64()) : null;
    var x = DepletionForecaster.Compute(pts, q.GetProperty("used").GetDouble(), now, reset);
    Console.WriteLine(JsonSerializer.Serialize(new {status=x.Status.ToString(), rate=x.RatePerHour, count=x.SampleCount, span=x.SampleSpan.TotalSeconds, left=x.TimeLeft?.TotalSeconds, shortText=ForecastText.Short(x,now), detail=ForecastText.Detail(x,now)}));
}
