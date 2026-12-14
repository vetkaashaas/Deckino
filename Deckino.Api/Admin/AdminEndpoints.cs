using Deckino.Api.Accounts;
using Deckino.Api.Catalogue;
using Deckino.Api.Data;
using Deckino.Api.Training;
using Microsoft.AspNetCore.Http.HttpResults;
using Microsoft.AspNetCore.Identity;
using Microsoft.EntityFrameworkCore;

namespace Deckino.Api.Admin;

// For accounts with users.is_admin set (by hand in the database): the website's Admin page.
public static class AdminEndpoints
{
    // 1 from an "Import now" until its run ends: RunAsync takes the sync's gate only once its task starts.
    private static int _starting;

    public static void MapAdminEndpoints(this WebApplication app)
    {
        var admin = app.MapGroup("/api/admin").RequireAuthorization().AddEndpointFilter(async (context, next) =>
        {
            var users = context.HttpContext.RequestServices.GetRequiredService<UserManager<User>>();
            return await users.GetUserAsync(context.HttpContext.User) is { IsAdmin: true }
                ? await next(context)
                : TypedResults.Forbid();
        });
        admin.MapGet("/catalogue", GetCatalogueAsync);
        admin.MapPost("/catalogue/sync", StartSync);
        admin.MapGet("/training-uploads", GetTrainingUploadsAsync);
        admin.MapPut("/training-uploads", SaveTrainingUploadsAsync);
        admin.MapGet("/scanner-fallbacks", GetScannerFallbacksAsync);
    }

    private static async Task<CatalogueStatus> GetCatalogueAsync(DeckinoDbContext db, CatalogueSync sync, CancellationToken ct)
    {
        var runs = await db.CatalogueSyncRuns.OrderByDescending(r => r.StartedAt).Take(10)
            .Select(r => new CatalogueRun(r.StartedAt, r.FinishedAt, r.BulkUpdatedAt, r.CardsRead, r.Inserted, r.Updated, r.Error))
            .ToListAsync(ct);
        return new CatalogueStatus(sync.IsRunning || Volatile.Read(ref _starting) == 1, sync.LastCheckedAt, runs);
    }

    // A full import takes minutes, longer than a request should: it runs on, and the page polls GetCatalogueAsync.
    private static IResult StartSync(CatalogueSync sync, IHostApplicationLifetime lifetime, ILogger<CatalogueSync> logger)
    {
        if (sync.IsRunning || Interlocked.Exchange(ref _starting, 1) == 1)
            return TypedResults.Problem("An import is already running.", statusCode: StatusCodes.Status409Conflict);
        _ = Task.Run(async () =>
        {
            try
            {
                await sync.RunAsync(force: true, lifetime.ApplicationStopping);
            }
            catch (Exception e) when (!lifetime.ApplicationStopping.IsCancellationRequested)
            {
                logger.LogError(e, "Catalogue sync started by an admin failed"); // the run records the error too
            }
            finally
            {
                Volatile.Write(ref _starting, 0);
            }
        });
        return TypedResults.NoContent();
    }

    private static async Task<List<ScannerFallbackSummary>> GetScannerFallbacksAsync(
        DeckinoDbContext db, CancellationToken ct, int limit = 100)
    {
        var take = Math.Clamp(limit, 1, 500);
        return await db.ScannerFallbackLogs.AsNoTracking()
            .OrderByDescending(l => l.CreatedAt)
            .Take(take)
            .Select(l => new ScannerFallbackSummary(
                l.Id,
                l.CreatedAt,
                l.UserId,
                l.Platform,
                l.Manufacturer,
                l.Brand,
                l.Model,
                l.OsVersion,
                l.AppVersion,
                l.Stage,
                l.Reason,
                l.ErrorMessage,
                l.DetailsJson))
            .ToListAsync(ct);
    }

    private static async Task<TrainingUploadSettings> GetTrainingUploadsAsync(DeckinoDbContext db, CancellationToken ct)
    {
        var row = await db.TrainingUploadConfigs.AsNoTracking()
            .FirstOrDefaultAsync(c => c.Id == TrainingUploadConfig.SingletonId, ct);
        return TrainingUploadSettings.From(row);
    }

    private static async Task<Results<Ok<TrainingUploadSettings>, ValidationProblem>> SaveTrainingUploadsAsync(
        SaveTrainingUploadSettingsRequest request, DeckinoDbContext db, CancellationToken ct)
    {
        var errors = new Dictionary<string, string[]>();
        if (!double.IsFinite(request.ClearMatchScore) || request.ClearMatchScore is < 0 or > 1)
            errors["clearMatchScore"] = ["Use a score between 0 and 1."];
        if (!double.IsFinite(request.ClearMatchMargin) || request.ClearMatchMargin is < 0 or > 1)
            errors["clearMatchMargin"] = ["Use a margin between 0 and 1."];
        if (!double.IsFinite(request.ClearAuditRate) || request.ClearAuditRate is < 0 or > 1)
            errors["clearAuditRate"] = ["Use an audit rate between 0 and 1 (0% to 100%)."];
        if (!double.IsFinite(request.CornerDisagreement) || request.CornerDisagreement is < 0 or > 0.5)
            errors["cornerDisagreement"] = ["Use a corner disagreement between 0 and 0.5."];
        if (request.SameSubjectIntervalMs is < 500 or > 60_000)
            errors["sameSubjectIntervalMs"] = ["Use a cooldown between 500 ms and 60,000 ms."];
        if (errors.Count > 0) return TypedResults.ValidationProblem(errors);

        var now = DateTimeOffset.UtcNow;
        var row = await db.TrainingUploadConfigs.FirstOrDefaultAsync(c => c.Id == TrainingUploadConfig.SingletonId, ct);
        if (row is null)
        {
            row = new TrainingUploadConfig { Id = TrainingUploadConfig.SingletonId };
            db.TrainingUploadConfigs.Add(row);
        }
        row.Enabled = request.Enabled;
        row.ClearMatchScore = Math.Round(request.ClearMatchScore, 4);
        row.ClearMatchMargin = Math.Round(request.ClearMatchMargin, 4);
        row.ClearAuditRate = Math.Round(request.ClearAuditRate, 4);
        row.CornerDisagreement = Math.Round(request.CornerDisagreement, 4);
        row.SameSubjectIntervalMs = request.SameSubjectIntervalMs;
        row.UpdatedAt = now;
        await db.SaveChangesAsync(ct);
        return TypedResults.Ok(TrainingUploadSettings.From(row));
    }
}

public record CatalogueStatus(bool Running, DateTimeOffset? LastCheckedAt, List<CatalogueRun> Runs);

public record CatalogueRun(
    DateTimeOffset StartedAt, DateTimeOffset? FinishedAt, DateTimeOffset BulkUpdatedAt, int CardsRead, int Inserted, int Updated,
    string? Error);

public record ScannerFallbackSummary(
    Guid Id, DateTimeOffset CreatedAt, Guid? UserId, string Platform, string? Manufacturer, string? Brand,
    string? Model, string? OsVersion, string? AppVersion, string Stage, string Reason, string? ErrorMessage,
    string DetailsJson);

