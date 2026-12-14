using Deckino.Api;
using Deckino.Api.Accounts;
using Deckino.Api.Admin;
using Deckino.Api.Binders;
using Deckino.Api.Catalogue;
using Deckino.Api.Data;
using Deckino.Api.Decks;
using Deckino.Api.Hosting;
using Deckino.Api.Import;
using Deckino.Api.Prices;
using Deckino.Api.Sharing;
using Deckino.Api.Training;
using Deckino.Api.Wishlist;
using Microsoft.AspNetCore.Diagnostics.HealthChecks;
using Microsoft.AspNetCore.HttpOverrides;
using Microsoft.AspNetCore.Identity;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Logging.Console;

// The API contract the app and the website generate their TypeScript types from: ../openapi/deckino.json, written by
// each Debug build (the csproj), which runs this file with a stand-in server. It runs as Development (no production
// secrets), without the database or the catalogue sync. Not served.
var writingSpec = System.Reflection.Assembly.GetEntryAssembly()?.GetName().Name == "GetDocument.Insider";
var builder = WebApplication.CreateBuilder(new WebApplicationOptions
{
    Args = args,
    EnvironmentName = writingSpec ? Environments.Development : null,
});
if (writingSpec) builder.Logging.ClearProviders(); // the data protection key ring still tries the database

// Railway reads JSON log lines (see JsonLogFormatter); plain text stays for local development.
if (!builder.Environment.IsDevelopment())
{
    builder.Logging.AddConsoleFormatter<JsonLogFormatter, ConsoleFormatterOptions>();
    builder.Logging.AddConsole(options => options.FormatterName = JsonLogFormatter.FormatterName);
}

// The biggest legitimate request is a large binder import (about 2 MB of JSON); Kestrel's default is 30 MB.
builder.WebHost.ConfigureKestrel(kestrel => kestrel.Limits.MaxRequestBodySize = 4_000_000);

// Railway supplies the port to listen on.
if (Environment.GetEnvironmentVariable("PORT") is { } port)
{
    builder.WebHost.UseUrls($"http://0.0.0.0:{port}");
}

builder.Services.AddDbContext<DeckinoDbContext>(options =>
    options
        .UseNpgsql(DatabaseConnection.Resolve(builder.Configuration),
            npgsql => npgsql.MigrationsHistoryTable("__ef_migrations_history"))
        .UseSnakeCaseNamingConvention());
builder.Services.AddProblemDetails();
// Numbers only as numbers (the web default also reads "5"), so the contract's numbers aren't number | string.
// Enums as their codes ("nonfoil", "NM"; Data/Codes.cs), never as numbers, so the contract lists the allowed values.
builder.Services.ConfigureHttpJsonOptions(options =>
{
    options.SerializerOptions.NumberHandling = System.Text.Json.Serialization.JsonNumberHandling.Strict;
    options.SerializerOptions.Converters.Add(
        new System.Text.Json.Serialization.JsonStringEnumConverter(System.Text.Json.JsonNamingPolicy.CamelCase, allowIntegerValues: false));
});
builder.Services.AddOpenApi(options =>
{
    options.ShouldInclude = api => api.RelativePath?.StartsWith("api/") == true && !api.RelativePath.StartsWith("api/dev/");
    // Not the host's URL, which changes with where it runs; the clients don't use it.
    options.AddDocumentTransformer((spec, _, _) =>
    {
        spec.Info.Title = "Deckino API";
        spec.Servers?.Clear();
        return Task.CompletedTask;
    });
});
builder.Services.AddHealthChecks()
    .AddDbContextCheck<DeckinoDbContext>("database")
    .AddCheck<CatalogueHealthCheck>("catalogue");

// Scryfall asks for an identifying User-Agent and an Accept header on every request.
builder.Services.AddHttpClient(CatalogueSync.HttpClientName, http =>
{
    http.DefaultRequestHeaders.UserAgent.ParseAdd("Deckino/1.0");
    http.DefaultRequestHeaders.Accept.ParseAdd("application/json;q=0.9,*/*;q=0.8");
});
builder.Services.AddSingleton<CatalogueSync>();
if (!writingSpec) builder.Services.AddHostedService(services => services.GetRequiredService<CatalogueSync>());
builder.Services.AddAccounts(builder.Configuration, builder.Environment);

// Railway's edge terminates HTTPS and tells the app who the client is in X-Real-IP (its documented header;
// X-Forwarded-For's hop count isn't documented) and the scheme in X-Forwarded-Proto. The rate limiter partitions
// by that IP. Railway's proxy address isn't fixed, so no known-proxy list.
builder.Services.Configure<ForwardedHeadersOptions>(options =>
{
    options.ForwardedHeaders = ForwardedHeaders.XForwardedFor | ForwardedHeaders.XForwardedProto;
    options.ForwardedForHeaderName = "X-Real-IP";
    options.ForwardLimit = 1;
    options.KnownIPNetworks.Clear();
    options.KnownProxies.Clear();
});

var app = builder.Build();
if (!writingSpec)
{
    app.Services.GetRequiredService<SiteLinks>(); // fail at startup, not at the first registration, without App:BaseUrl

    using var scope = app.Services.CreateScope();
    var db = scope.ServiceProvider.GetRequiredService<DeckinoDbContext>();
    // Migrations only (this context is gone after): CardPrices rewrites the whole price history.
    db.Database.SetCommandTimeout(TimeSpan.FromMinutes(5));
    await db.Database.MigrateAsync();

    // Development and E2E only (never production): an admin to sign in with, from Dev:Admin. An existing account
    // with that email is made an admin and keeps its password.
    if (app.Environment.IsDevelopment() && app.Configuration.GetSection("Dev:Admin") is { } admin && admin.Exists())
    {
        var users = scope.ServiceProvider.GetRequiredService<UserManager<User>>();
        var user = await users.FindByEmailAsync(admin["Email"]!);
        IdentityResult? result = null;
        if (user is null)
        {
            user = new User
            {
                UserName = admin["Username"],
                Email = admin["Email"],
                CreatedAt = DateTimeOffset.UtcNow,
                EmailConfirmed = true,
                IsAdmin = true
            };
            result = await users.CreateAsync(user, admin["Password"]!);
        }
        else if (!user.IsAdmin || !user.EmailConfirmed)
        {
            user.IsAdmin = user.EmailConfirmed = true;
            result = await users.UpdateAsync(user);
        }
        if (result is { Succeeded: false })
            throw new InvalidOperationException($"Dev:Admin: {string.Join(" ", result.Errors.Select(e => e.Description))}");
    }
}

app.UseForwardedHeaders();
if (!app.Environment.IsDevelopment()) app.UseHsts();
app.UseWebSecurity();
app.MapAppConfig(); // also puts the app version on the request's log lines
// A body that doesn't bind (an unknown code, a string for a number) is the caller's 400. Development throws it rather
// than answering, which would otherwise come back as a 500.
app.UseExceptionHandler(new ExceptionHandlerOptions
{
    StatusCodeSelector = error => error is BadHttpRequestException bad ? bad.StatusCode : StatusCodes.Status500InternalServerError,
});
app.UseStatusCodePages();
// /index.html is the home page too: through the SPA fallback below, with its link preview, not as the raw file.
app.Use((http, next) =>
{
    if (http.Request.Path.Equals("/index.html", StringComparison.OrdinalIgnoreCase)) http.Request.Path = "/";
    return next(http);
});
app.UseStaticFiles();
app.UseRouting();
app.UseAuthentication();
app.UseBearerSecurityStamp();
app.UseAuthorization();
app.UseRateLimiter();

var healthJson = new System.Text.Json.JsonSerializerOptions { DefaultIgnoreCondition = System.Text.Json.Serialization.JsonIgnoreCondition.WhenWritingNull };
app.MapHealthChecks("/api/health", new HealthCheckOptions
{
    ResponseWriter = (context, report) => context.Response.WriteAsJsonAsync(new
    {
        status = report.Status.ToString(),
        checks = report.Entries.ToDictionary(e => e.Key, e => e.Value.Status.ToString()),
        // Why a check isn't healthy; left out when all are.
        problems = report.Entries.Where(e => e.Value.Description is not null).ToDictionary(e => e.Key, e => e.Value.Description)
            is { Count: > 0 } problems ? problems : null,
    }, healthJson),
});

app.MapCardEndpoints();
app.MapAccountEndpoints();
app.MapDeckEndpoints();
app.MapPublicDeckEndpoints();
app.MapCommanderOfTheDay();
app.MapBinderEndpoints();
app.MapWishlistEndpoints();
app.MapPriceEndpoints();
app.MapImportEndpoints();
app.MapSharePreviews();
var trainingBucket = TrainingBucket.From(app.Configuration);
app.MapTrainingCaptureEndpoints(trainingBucket);
app.MapModelEndpoints(trainingBucket);
app.MapAppLogEndpoints();
app.MapScannerFallbackEndpoints();
app.MapAdminEndpoints();
if (app.Environment.IsDevelopment())
{
    // The account emails the log sender recorded for an address (how E2E tests follow emailed links).
    app.MapGet("/api/dev/account-emails", (string to, LogAccountEmails emails) => emails.SentTo(to));
    // Each account email rendered with sample data, as HTML or (?format=text) plain text. The E2E run screenshots them.
    app.MapGet("/api/dev/emails/{name}", (string name, string? format, AccountEmailTemplates templates) =>
        templates.Sample(name) is not { } email ? Results.NotFound()
        : format == "text" ? Results.Text(email.Text, "text/plain; charset=utf-8")
        : Results.Content(email.Html, "text/html; charset=utf-8"));
    // Sets the minimum app version until the API restarts, so the app's E2E flows can see the update screen.
    app.MapPut("/api/dev/app/minimum-version", (IConfiguration configuration, MinimumVersionRequest body) =>
    {
        configuration["App:MinimumVersion"] = body.MinimumVersion;
        return Results.NoContent();
    });
    // A server error, to check what the error response gives away (nothing but a reference for the logs).
    app.MapGet("/api/dev/throw", () => { throw new InvalidOperationException("Test failure with a secret detail."); });
    // Forgets the Commander of the Day, so the next request picks it again (E2E: the pick must be deterministic).
    app.MapDelete("/api/dev/commander-of-the-day", () => { CommanderOfTheDay.Forget(); return Results.NoContent(); });
    // Imports the catalogue now, even if it is up to date (waits for any sync already running). full=false: as a new
    // file would, comparing only the printings whose fingerprint changed.
    app.MapPost("/api/dev/catalogue/sync", (CatalogueSync sync, CancellationToken ct, bool? full) =>
        sync.RunAsync(force: true, ct, refreshMarket: false, full));
    // Replaces a printing's price history before today (today's point is its current price), since the fixture only
    // has today's prices. Each point is a change: the history fills the days up to the next one. Whole history, not
    // just these days: the E2E database outlives a run, and runs on other days leave rows at other dates.
    app.MapPost("/api/dev/prices/{id:guid}", async (Guid id, List<PricePoint> points, DeckinoDbContext db, CancellationToken ct) =>
    {
        var today = DateOnly.FromDateTime(DateTime.UtcNow);
        var dates = points.Select(p => p.Date).ToList();
        await db.CardPriceSnapshots
            .Where(s => s.ScryfallId == id && s.Provider == PriceEndpoints.Provider && (s.Date < today || dates.Contains(s.Date)))
            .ExecuteDeleteAsync(ct);
        db.CardPriceSnapshots.AddRange(points.Select(p => new CardPriceSnapshot
        {
            ScryfallId = id, Provider = PriceEndpoints.Provider, Date = p.Date,
            Usd = p.Usd, UsdFoil = p.UsdFoil, UsdEtched = p.UsdEtched, Eur = p.Eur, EurFoil = p.EurFoil,
        }));
        await db.SaveChangesAsync(ct);
        PriceEndpoints.ForgetMarket();
        return Results.NoContent();
    });
}

// Unknown API routes are 404 ProblemDetails; everything else (the home page too) is the SPA, with its link preview.
app.Map("/api/{**rest}", () => Results.Problem(statusCode: StatusCodes.Status404NotFound));
app.MapFallback("{*path:nonfile}", SharePreviews.SitePageAsync);

app.Run();
