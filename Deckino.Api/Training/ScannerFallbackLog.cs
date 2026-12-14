using System.Security.Claims;
using System.Text.Json;
using Deckino.Api.Data;
using Microsoft.AspNetCore.Http.Features;

namespace Deckino.Api.Training;

// One verbose diagnostic record per device/session that falls back from GPU (Vulkan/Metal) to CPU resize
// during scanning. Persisted in PostgreSQL so we can query models, OS/driver fingerprints, camera formats,
// and exact failure reasons across the fleet.
public sealed class ScannerFallbackLog
{
    public Guid Id { get; set; }
    public DateTimeOffset CreatedAt { get; set; }
    public Guid? UserId { get; set; }
    public string Platform { get; set; } = "";
    public string? Manufacturer { get; set; }
    public string? Brand { get; set; }
    public string? Model { get; set; }
    public string? OsVersion { get; set; }
    public string? AppVersion { get; set; }
    public string Stage { get; set; } = "";
    public string Reason { get; set; } = "";
    public string? ErrorMessage { get; set; }
    public string DetailsJson { get; set; } = "{}";
}

public sealed record ScannerFallbackReport(
    string Platform,
    string Stage,
    string Reason,
    string? Manufacturer = null,
    string? Brand = null,
    string? Model = null,
    string? OsVersion = null,
    string? AppVersion = null,
    string? ErrorMessage = null,
    JsonElement? Details = null);

public static class ScannerFallbackEndpoints
{
    private const long MaxBodyBytes = 65_536;
    private const int MaxDetailsBytes = 48_000;

    public static void MapScannerFallbackEndpoints(this WebApplication app)
    {
        app.MapPost("/api/scanner-fallbacks", (HttpContext http, DeckinoDbContext db, ILoggerFactory logs, CancellationToken ct) =>
                ReportAsync(http, db, logs.CreateLogger("ScannerFallback"), ct))
            .AllowAnonymous()
            .RequireRateLimiting(TrainingCaptureEndpoints.UploadLimit)
            .Accepts<ScannerFallbackReport>("application/json")
            .Produces(StatusCodes.Status204NoContent);
    }

    private static async Task<IResult> ReportAsync(
        HttpContext http, DeckinoDbContext db, ILogger log, CancellationToken ct)
    {
        if (http.Features.Get<IHttpMaxRequestBodySizeFeature>() is { IsReadOnly: false } limit)
            limit.MaxRequestBodySize = MaxBodyBytes;

        ScannerFallbackReport? report;
        try
        {
            report = await http.Request.ReadFromJsonAsync<ScannerFallbackReport>(ct);
        }
        catch (Exception error) when (error is JsonException or BadHttpRequestException)
        {
            return Results.BadRequest(new { title = "The fallback report is not valid JSON or is too large." });
        }

        if (report is null
            || string.IsNullOrWhiteSpace(report.Platform)
            || string.IsNullOrWhiteSpace(report.Stage)
            || string.IsNullOrWhiteSpace(report.Reason))
        {
            return Results.BadRequest(new { title = "Platform, stage, and reason are required." });
        }

        var detailsJson = report.Details is { ValueKind: not JsonValueKind.Undefined and not JsonValueKind.Null } details
            ? details.GetRawText()
            : "{}";
        if (detailsJson.Length > MaxDetailsBytes)
        {
            return Results.BadRequest(new { title = "Details payload exceeds the size limit." });
        }

        Guid? userId = Guid.TryParse(http.User.FindFirstValue(ClaimTypes.NameIdentifier), out var parsed)
            ? parsed
            : null;

        var entry = new ScannerFallbackLog
        {
            CreatedAt = DateTimeOffset.UtcNow,
            UserId = userId,
            Platform = Truncate(report.Platform.Trim(), 16)!,
            Manufacturer = Truncate(report.Manufacturer?.Trim(), 100),
            Brand = Truncate(report.Brand?.Trim(), 100),
            Model = Truncate(report.Model?.Trim(), 120),
            OsVersion = Truncate(report.OsVersion?.Trim(), 64),
            AppVersion = Truncate(report.AppVersion?.Trim(), 32),
            Stage = Truncate(report.Stage.Trim(), 64)!,
            Reason = Truncate(report.Reason.Trim(), 200)!,
            ErrorMessage = Truncate(report.ErrorMessage?.Trim(), 4000),
            DetailsJson = detailsJson,
        };

        db.ScannerFallbackLogs.Add(entry);
        await db.SaveChangesAsync(ct);

        log.LogWarning(
            "ScannerFallback {Platform} {Manufacturer} {Model} OS={OsVersion} App={AppVersion} Stage={Stage} Reason={Reason} Error={ErrorMessage}",
            entry.Platform, entry.Manufacturer, entry.Model, entry.OsVersion, entry.AppVersion,
            entry.Stage, entry.Reason, entry.ErrorMessage);

        return Results.NoContent();
    }

    private static string? Truncate(string? value, int maxLength) =>
        string.IsNullOrEmpty(value) ? null : value.Length <= maxLength ? value : value[..maxLength];
}
