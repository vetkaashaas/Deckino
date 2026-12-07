using System.Net;
using System.Security.Claims;
using System.Threading.RateLimiting;
using Deckino.Api.Data;
using Microsoft.AspNetCore.Authentication.Cookies;
using Microsoft.AspNetCore.DataProtection;
using Microsoft.AspNetCore.Identity;
using Microsoft.EntityFrameworkCore;

namespace Deckino.Api.Accounts;

public static class AccountSetup
{
    public static IServiceCollection AddAccounts(this IServiceCollection services, IConfiguration configuration, IHostEnvironment environment)
    {
        // The website signs in with a cookie, the app with bearer tokens (AuthEndpoints). A request with an
        // Authorization header is the app's; every endpoint takes either.
        var auth = services.AddAuthentication(ClientScheme)
            .AddPolicyScheme(ClientScheme, null, options => options.ForwardDefaultSelector = context =>
                IsBearerRequest(context.Request) ? IdentityConstants.BearerScheme : IdentityConstants.ApplicationScheme)
            .AddBearerToken(IdentityConstants.BearerScheme, options =>
            {
                options.BearerTokenExpiration = TimeSpan.FromHours(1);
                options.RefreshTokenExpiration = TimeSpan.FromDays(30);
            });
        auth.AddIdentityCookies();
        auth.AddExternalLogins(configuration); // Google and Apple, when their keys are set
        services.AddAuthorization();
        services
            .AddIdentityCore<User>(options =>
            {
                options.User.RequireUniqueEmail = true;
                options.User.AllowedUserNameCharacters = ""; // UsernameValidator owns the username rules
                // Length over composition rules (NIST 800-63B).
                options.Password.RequiredLength = 8;
                options.Password.RequiredUniqueChars = 1;
                options.Password.RequireDigit = false;
                options.Password.RequireLowercase = false;
                options.Password.RequireUppercase = false;
                options.Password.RequireNonAlphanumeric = false;
                options.Lockout.AllowedForNewUsers = true;
                options.Lockout.MaxFailedAccessAttempts = 5;
                options.Lockout.DefaultLockoutTimeSpan = TimeSpan.FromMinutes(15);
            })
            .AddUserValidator<UsernameValidator>()
            .AddPasswordValidator<PasswordLengthValidator>()
            .AddSignInManager()
            .AddEntityFrameworkStores<DeckinoDbContext>()
            .AddDefaultTokenProviders();

        services.ConfigureApplicationCookie(options =>
        {
            options.Cookie.Name = "deckino.auth";
            options.Cookie.HttpOnly = true;
            options.Cookie.SameSite = SameSiteMode.Lax;
            options.Cookie.SecurePolicy = CookieSecurePolicy.SameAsRequest; // HTTPS on Railway via X-Forwarded-Proto
            options.ExpireTimeSpan = TimeSpan.FromDays(30);
            options.SlidingExpiration = true;
            // An API answers with a status code, not a redirect to a login page.
            options.Events = new CookieAuthenticationEvents
            {
                OnRedirectToLogin = context => SetStatus(context.Response, StatusCodes.Status401Unauthorized),
                OnRedirectToAccessDenied = context => SetStatus(context.Response, StatusCodes.Status403Forbidden),
            };
        });
        // How soon a password change or deleted account ends other sessions.
        services.Configure<SecurityStampValidatorOptions>(options => options.ValidationInterval = TimeSpan.FromMinutes(5));

        services.AddDataProtection().SetApplicationName("Deckino").PersistKeysToDbContext<DeckinoDbContext>();

        services.AddSingleton<LogAccountEmails>();
        services.AddSingleton<AccountEmailTemplates>();
        // Mailgun when it's configured. Production must have it: the log sender writes live account links to the
        // logs. Development (and E2E, which blanks Mailgun:ApiKey) keeps the log sender.
        if (MailgunOptions.Read(configuration) is { } mailgun)
        {
            services.AddSingleton(mailgun);
            services.AddHttpClient(MailgunOptions.HttpClientName, http => MailgunAccountEmails.Configure(http, mailgun));
            services.AddSingleton<MailgunAccountEmails>();
            services.AddHostedService(provider => provider.GetRequiredService<MailgunAccountEmails>());
            services.AddSingleton<IAccountEmails>(provider => Throttled<MailgunAccountEmails>(provider));
        }
        else if (environment.IsProduction())
        {
            throw new InvalidOperationException(
                "Production sends account emails through Mailgun: set Mailgun:ApiKey, Mailgun:Domain and Mailgun:From.");
        }
        else
        {
            services.AddSingleton<IAccountEmails>(provider => Throttled<LogAccountEmails>(provider));
        }
        services.AddSingleton<SiteLinks>();

        services.AddRateLimiter(options =>
        {
            options.AddPolicy(AccountEndpoints.LoginLimit, context => PerIp(context, 10, TimeSpan.FromMinutes(1)));
            options.AddPolicy(AccountEndpoints.RegisterLimit, context => PerIp(context, 10, TimeSpan.FromHours(1)));
            options.AddPolicy(AccountEndpoints.PasswordCheckLimit, context => PerClient(context, 10, TimeSpan.FromMinutes(1)));
            options.AddPolicy(AccountEndpoints.EmailLimit, context => PerIp(context, 5, TimeSpan.FromMinutes(15)));
            // The scanner sends one capture every 2 s per card at most; this caps what one account can store.
            options.AddPolicy(Training.TrainingCaptureEndpoints.UploadLimit, context => PerClient(context, 60, TimeSpan.FromMinutes(1)));
            // Every API call, on top of the endpoint limits above: plenty for the site (searches, autosaves, legality
            // checks), but one client can't keep the expensive queries busy. Loopback is local only (on Railway the
            // client IP is always the edge's X-Real-IP), so local tools and the E2E run aren't limited by it.
            options.GlobalLimiter = PartitionedRateLimiter.Create<HttpContext, string>(context =>
                !context.Request.Path.StartsWithSegments("/api")
                || environment.IsDevelopment() && context.Connection.RemoteIpAddress is { } ip && IPAddress.IsLoopback(ip)
                    ? RateLimitPartition.GetNoLimiter("")
                    : PerClient(context, ApiPerMinute, TimeSpan.FromMinutes(1)));
            options.OnRejected = async (context, ct) =>
            {
                // Logged so the partitioning can be checked: behind Railway this must be the visitor's IP.
                context.HttpContext.RequestServices.GetRequiredService<ILoggerFactory>().CreateLogger("RateLimit")
                    .LogWarning("Rate limit reached for {ClientIp} on {Path}",
                        context.HttpContext.Connection.RemoteIpAddress, context.HttpContext.Request.Path);
                context.HttpContext.Response.StatusCode = StatusCodes.Status429TooManyRequests;
                await context.HttpContext.Response.WriteAsJsonAsync(new
                {
                    title = "Too many attempts. Wait a few minutes, then try again.",
                    status = StatusCodes.Status429TooManyRequests,
                }, ct);
            };
        });
        return services;
    }

    private static ThrottledAccountEmails Throttled<TSender>(IServiceProvider provider) where TSender : IAccountEmails =>
        new(provider.GetRequiredService<TSender>(), provider.GetRequiredService<ILogger<ThrottledAccountEmails>>());

    public const int ApiPerMinute = 600;

    // Partitioned by account when signed in, else by client IP. Phones behind a carrier's NAT share one IP, so
    // signed-in apps must not share a limit.
    private static RateLimitPartition<string> PerClient(HttpContext context, int permits, TimeSpan window) =>
        context.User.FindFirstValue(ClaimTypes.NameIdentifier) is { } user
            ? RateLimitPartition.GetFixedWindowLimiter("user:" + user,
                _ => new FixedWindowRateLimiterOptions { PermitLimit = permits, Window = window })
            : PerIp(context, permits, window);

    // By client IP; behind Railway that is X-Real-IP (see UseForwardedHeaders in Program.cs). The login, register and
    // email limits stay per IP even when signed in, so a throwaway account can't lift them. They are loose enough for
    // a carrier's NAT: account lockout is what stops password guessing, and an app logs in about once a month.
    private static RateLimitPartition<string> PerIp(HttpContext context, int permits, TimeSpan window) =>
        RateLimitPartition.GetFixedWindowLimiter(
            context.Connection.RemoteIpAddress?.ToString() ?? "unknown",
            _ => new FixedWindowRateLimiterOptions { PermitLimit = permits, Window = window });

    private const string ClientScheme = "Deckino";

    public static bool IsBearerRequest(HttpRequest request) =>
        request.Headers.Authorization.ToString().StartsWith("Bearer ", StringComparison.OrdinalIgnoreCase);

    // A bearer token isn't checked against the database by its handler, so it would outlive a password change,
    // sign-out or deleted account by up to an hour. One lookup per app request ends it at once, as the cookie's
    // security stamp check does every 5 minutes.
    public static void UseBearerSecurityStamp(this WebApplication app) => app.Use(async (http, next) =>
    {
        if (IsBearerRequest(http.Request) && http.User.Identity?.IsAuthenticated == true)
        {
            var valid = await http.RequestServices.GetRequiredService<SignInManager<User>>().ValidateSecurityStampAsync(http.User) is not null;
            if (valid && Guid.TryParse(http.User.FindFirstValue(AccountEndpoints.SessionIdClaim), out var sessionId))
            {
                var db = http.RequestServices.GetRequiredService<DeckinoDbContext>();
                valid = await db.AppSessions.AsNoTracking()
                    .AnyAsync(s => s.Id == sessionId && s.RevokedAt == null && s.ExpiresAt > DateTimeOffset.UtcNow, http.RequestAborted);
            }
            if (!valid) http.User = new ClaimsPrincipal(new ClaimsIdentity());
        }
        await next(http);
    });

    private static Task SetStatus(HttpResponse response, int status)
    {
        response.StatusCode = status;
        return Task.CompletedTask;
    }
}
