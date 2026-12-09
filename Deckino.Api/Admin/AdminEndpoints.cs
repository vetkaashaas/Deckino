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
        admin.MapGet("/beta-signups", GetBetaSignupsAsync);
        admin.MapPost("/beta-signups/{id:guid}/invite", SendBetaInviteAsync);
        admin.MapGet("/training-uploads", GetTrainingUploadsAsync);
        admin.MapPut("/training-uploads", SaveTrainingUploadsAsync);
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

    private static async Task<AdminBetaStatus> GetBetaSignupsAsync(DeckinoDbContext db, CancellationToken ct)
    {
        var webOnlyUsers = await db.Users.CountAsync(u => u.LastAppSignInAt == null, ct);
        var signups = await (
            from b in db.BetaSignups
            join u in db.Users on b.UserId equals u.Id
            orderby b.InvitedAt != null, b.CreatedAt descending
            select new AdminBetaSignup(
                b.Id, u.UserName ?? "", u.Email ?? "", b.GooglePlayEmail, b.PhoneModel, b.CreatedAt, b.InvitedAt,
                u.LastAppSignInAt != null))
            .ToListAsync(ct);
        return new AdminBetaStatus(webOnlyUsers, signups);
    }

    private static async Task<IResult> SendBetaInviteAsync(
        Guid id, DeckinoDbContext db, IAccountEmails emails, CancellationToken ct)
    {
        var signup = await db.BetaSignups.FirstOrDefaultAsync(b => b.Id == id, ct);
        if (signup is null) return TypedResults.NotFound();
        await emails.SendBetaInviteAsync(signup.GooglePlayEmail);
        signup.InvitedAt = DateTimeOffset.UtcNow;
        await db.SaveChangesAsync(ct);
        return TypedResults.NoContent();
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

public record AdminBetaStatus(int WebOnlyUsers, List<AdminBetaSignup> Signups);

public record AdminBetaSignup(
    Guid Id, string Username, string AccountEmail, string GooglePlayEmail, string? PhoneModel,
    DateTimeOffset CreatedAt, DateTimeOffset? InvitedAt, bool HasUsedApp);
