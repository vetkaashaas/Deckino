using System.Collections.Concurrent;
using System.Security.Claims;
using System.Security.Cryptography;
using System.Text.RegularExpressions;
using Deckino.Api.Data;
using Microsoft.AspNetCore.Authentication;
using Microsoft.AspNetCore.DataProtection;
using Microsoft.AspNetCore.Http.HttpResults;
using Microsoft.AspNetCore.Identity;
using Microsoft.IdentityModel.JsonWebTokens;
using Microsoft.IdentityModel.Protocols;
using Microsoft.IdentityModel.Protocols.OpenIdConnect;
using Microsoft.IdentityModel.Tokens;

namespace Deckino.Api.Accounts;

// "Continue with Google / Apple" on the website. Each provider is on only when its keys are set, so the site shows
// just the buttons that work:
//   Authentication:Google:ClientId, ClientSecret
//   Authentication:Apple:ClientId (the Services ID), TeamId, KeyId, PrivateKey (the .p8 file's text)
// The provider calls back to /signin-google or /signin-apple (register those as redirect URIs). Apple posts its
// answer from another site, so its callback must stay outside /api (WebSecurity refuses cross-site API posts).
// The handler stores the provider's identity in Identity's external cookie and sends the browser to
// /api/account/external/callback, which signs in to the Deckino account with that login, or with that email, or a
// new one.
// The app signs in with Google natively instead (Android's Credential Manager sheet): it sends the ID token Google gave
// it to POST /api/auth/google (GoogleTokenAsync), which finds or makes the account the same way and answers with a
// token pair. The token is issued to the website's client ID (the app asks for it as its serverClientId, from
// /api/app/config), so Authentication:Google:ClientId is the only setting.
public static partial class ExternalLogins
{
    private const string EmailVerified = "email_verified";

    public static void AddExternalLogins(this AuthenticationBuilder auth, IConfiguration configuration)
    {
        var google = configuration.GetSection("Authentication:Google");
        if (google["ClientId"] is { Length: > 0 } googleId)
        {
            auth.AddGoogle(options =>
            {
                options.SignInScheme = IdentityConstants.ExternalScheme;
                options.ClientId = googleId;
                options.ClientSecret = google["ClientSecret"]!;
                // Google's userinfo says whether it has verified the address; only a verified one may join an account.
                options.ClaimActions.MapJsonKey(EmailVerified, "verified_email");
                options.ClaimActions.MapJsonKey(EmailVerified, EmailVerified);
            });
        }

        var apple = configuration.GetSection("Authentication:Apple");
        if (apple["ClientId"] is { Length: > 0 } appleId)
        {
            auth.AddApple(options =>
            {
                options.SignInScheme = IdentityConstants.ExternalScheme;
                options.ClientId = appleId;
                options.TeamId = apple["TeamId"]!;
                options.KeyId = apple["KeyId"]!;
                options.GenerateClientSecret = true;
                var key = apple["PrivateKey"]!;
                options.PrivateKey = (_, _) => Task.FromResult(key.AsMemory());
                options.Scope.Add("email");
                options.Scope.Add("name");
            });
        }
    }

    public static void MapExternalLoginEndpoints(this RouteGroupBuilder account)
    {
        account.MapGet("/external", ProvidersAsync);
        account.MapGet("/external/{provider}", ChallengeAsync).RequireRateLimiting(AccountEndpoints.LoginLimit);
        account.MapGet("/external/callback", CallbackAsync).RequireRateLimiting(AccountEndpoints.LoginLimit);
    }

    // The providers that are set up ("Google", "Apple"), for the login and sign-up buttons.
    private static async Task<string[]> ProvidersAsync(SignInManager<User> signIn) =>
        (await signIn.GetExternalAuthenticationSchemesAsync()).Select(s => s.Name).ToArray();

    // A link, not a fetch: the browser goes to the provider and comes back through the callback.
    private static async Task<IResult> ChallengeAsync(string provider, string? returnTo, SignInManager<User> signIn)
    {
        if ((await signIn.GetExternalAuthenticationSchemesAsync()).All(s => s.Name != provider)) return Results.NotFound();
        var callback = $"/api/account/external/callback?returnTo={Uri.EscapeDataString(SafeReturnTo(returnTo))}";
        return Results.Challenge(signIn.ConfigureExternalAuthenticationProperties(provider, callback), [provider]);
    }

    // Signs in and goes on to returnTo, or back to the login page with ?error= (the page explains it).
    private static async Task<IResult> CallbackAsync(
        string? returnTo, HttpContext http, UserManager<User> users, SignInManager<User> signIn, ILogger<User> log)
    {
        var info = await signIn.GetExternalLoginInfoAsync();
        await http.SignOutAsync(IdentityConstants.ExternalScheme); // one use
        if (info is null) return Failed("external");

        // Apple only hands out addresses it has verified (its relay addresses too); Google says so per address.
        var verified = info.LoginProvider != GoogleProvider
            || string.Equals(info.Principal.FindFirstValue(EmailVerified), "true", StringComparison.OrdinalIgnoreCase);
        var (user, error) = await FindOrCreateAsync(info, info.Principal.FindFirstValue(ClaimTypes.Email), verified,
            info.Principal.FindFirstValue(ClaimTypes.Name), users, signIn, log);
        if (user is null) return Failed(error!);
        await signIn.SignInAsync(user, isPersistent: true, info.LoginProvider);
        return Results.LocalRedirect(SafeReturnTo(returnTo));
    }

    private static readonly TimeSpan NonceLifetime = TimeSpan.FromMinutes(5);
    private static readonly ConcurrentDictionary<string, DateTimeOffset> UsedNonces = new();

    // Issues a single-use, 5-minute nonce for the app's Google sign-in sheet so a leaked ID token can't be replayed.
    internal static Results<Ok<GoogleNonceResponse>, NotFound> GoogleNonceAsync(
        IConfiguration configuration, IDataProtectionProvider dataProtection)
    {
        if (configuration["Authentication:Google:ClientId"] is not { Length: > 0 }) return TypedResults.NotFound();
        var nonce = Convert.ToHexStringLower(RandomNumberGenerator.GetBytes(16));
        var protector = dataProtection.CreateProtector("Deckino.GoogleNonce").ToTimeLimitedDataProtector();
        return TypedResults.Ok(new GoogleNonceResponse(nonce, protector.Protect(nonce, NonceLifetime)));
    }

    // The app's Google sign-in: the ID token from Android's Credential Manager for a token pair.
    internal static async Task<Results<SignInHttpResult, ProblemHttpResult, NotFound>> GoogleTokenAsync(
        GoogleTokenRequest request, IConfiguration configuration, IDataProtectionProvider dataProtection,
        UserManager<User> users, SignInManager<User> signIn, DeckinoDbContext db, ILogger<User> log)
    {
        if (configuration["Authentication:Google:ClientId"] is not { Length: > 0 } clientId) return TypedResults.NotFound();

        string expectedNonce;
        try
        {
            if (string.IsNullOrEmpty(request.NonceToken)) return Problem(ExternalProblem);
            var protector = dataProtection.CreateProtector("Deckino.GoogleNonce").ToTimeLimitedDataProtector();
            expectedNonce = protector.Unprotect(request.NonceToken);
        }
        catch (CryptographicException)
        {
            log.LogWarning("A Google sign-in nonce from the app was invalid or expired");
            return Problem(ExternalProblem);
        }

        // Signed by Google, for Deckino's client ID, not expired, and carrying our single-use nonce.
        var check = await new JsonWebTokenHandler().ValidateTokenAsync(request.IdToken ?? "", new TokenValidationParameters
        {
            ConfigurationManager = GoogleKeys,
            ValidIssuers = ["https://accounts.google.com", "accounts.google.com"],
            ValidAudience = clientId,
        });
        var tokenNonce = check.ClaimsIdentity?.FindFirst("nonce")?.Value;
        if (!check.IsValid || check.ClaimsIdentity?.FindFirst("sub")?.Value is not { Length: > 0 } subject
            || tokenNonce is null
            || !CryptographicOperations.FixedTimeEquals(System.Text.Encoding.UTF8.GetBytes(tokenNonce), System.Text.Encoding.UTF8.GetBytes(expectedNonce))
            || !TryConsumeNonce(expectedNonce))
        {
            log.LogWarning(check.Exception, "A Google ID token from the app was refused");
            return Problem(ExternalProblem);
        }

        var claims = check.ClaimsIdentity;
        var verified = string.Equals(claims.FindFirst("email_verified")?.Value, "true", StringComparison.OrdinalIgnoreCase);
        var (user, error) = await FindOrCreateAsync(new UserLoginInfo(GoogleProvider, subject, GoogleProvider),
            claims.FindFirst("email")?.Value, verified, claims.FindFirst("name")?.Value, users, signIn, log);
        if (user is null) return Problem(error == "external-email" ? EmailProblem : ExternalProblem);
        return await AccountEndpoints.BearerSignInAsync(signIn, db, user);

        static ProblemHttpResult Problem((string Message, int Status) problem) =>
            TypedResults.Problem(problem.Message, statusCode: problem.Status);
    }

    private static bool TryConsumeNonce(string nonce)
    {
        var now = DateTimeOffset.UtcNow;
        if (UsedNonces.Count > 1000)
        {
            foreach (var entry in UsedNonces)
            {
                if (entry.Value <= now) UsedNonces.TryRemove(entry.Key, out _);
            }
        }
        return UsedNonces.TryAdd(nonce, now + NonceLifetime);
    }

    // The website's wording for the same failures (Deckino.Web LoginPage).
    private static readonly (string, int) ExternalProblem =
        ("We couldn't sign you in with that account. Try again, or sign in with your email.", StatusCodes.Status401Unauthorized);
    private static readonly (string, int) EmailProblem =
        ("That account has no verified email address to sign in with. Sign in with your email instead.", StatusCodes.Status403Forbidden);

    // Google's signing keys, fetched once and refreshed as Google rotates them.
    private static readonly ConfigurationManager<OpenIdConnectConfiguration> GoogleKeys = new(
        "https://accounts.google.com/.well-known/openid-configuration",
        new OpenIdConnectConfigurationRetriever(), new HttpDocumentRetriever());

    // The account already holding this login, else the one with this (verified) email, linked now, else a new one.
    // The error is the login page's ?error= code.
    private static async Task<(User? User, string? Error)> FindOrCreateAsync(UserLoginInfo login, string? email,
        bool verified, string? name, UserManager<User> users, SignInManager<User> signIn, ILogger log)
    {
        // Signed in with this provider before.
        if (await users.FindByLoginAsync(login.LoginProvider, login.ProviderKey) is { } linked)
        {
            return await users.IsLockedOutAsync(linked) || !await signIn.CanSignInAsync(linked)
                ? (null, "external")
                : (linked, null);
        }

        email = email?.Trim();
        if (string.IsNullOrEmpty(email) || !verified) return (null, "external-email");

        var user = await users.FindByEmailAsync(email);
        if (user is null)
        {
            user = await CreateAsync(users, email, name);
            if (user is null) return (null, "external");
        }
        else if (!user.EmailConfirmed)
        {
            // Someone registered this address without ever proving they own it; the provider just proved who does.
            // Their password goes, so it can't be used to get into the owner's account.
            user.EmailConfirmed = true;
            await users.UpdateAsync(user);
            if (await users.HasPasswordAsync(user)) await users.RemovePasswordAsync(user);
        }
        else if (await users.IsLockedOutAsync(user) || !await signIn.CanSignInAsync(user))
        {
            return (null, "external");
        }

        var added = await users.AddLoginAsync(user, login);
        if (!added.Succeeded)
        {
            log.LogWarning("Adding the {Provider} login to user {UserId} failed: {Errors}", login.LoginProvider, user.Id,
                string.Join(" ", added.Errors.Select(e => e.Code)));
            return (null, "external");
        }
        return (user, null);
    }

    private const string GoogleProvider = "Google";

    // A new account with a confirmed email and no password (forgot password sets one). The username comes from the
    // provider's name or the email, a suggestion the person confirms or changes next (PickUsername).
    private static async Task<User?> CreateAsync(UserManager<User> users, string email, string? name)
    {
        var stem = NotAllowed().Replace(name ?? "", "");
        if (stem.Length < 3) stem = NotAllowed().Replace(email.Split('@')[0], "");
        if (stem.Length < 3) stem = "player";
        stem = stem[..Math.Min(stem.Length, 15)];

        for (var attempt = 0; attempt < 5; attempt++)
        {
            var user = new User
            {
                UserName = attempt == 0 ? stem : $"{stem}{Random.Shared.Next(1000, 100000)}",
                Email = email,
                EmailConfirmed = true,
                CreatedAt = DateTimeOffset.UtcNow,
                PickUsername = true,
            };
            var created = await users.CreateAsync(user);
            if (created.Succeeded) return user;
            // Only a taken or reserved username is worth another try (a second sign-in at once took the email).
            if (!created.Errors.All(e => e.Code is nameof(IdentityErrorDescriber.DuplicateUserName) or "ReservedUserName")) return null;
        }
        return null;
    }

    [GeneratedRegex("[^A-Za-z0-9_-]")]
    private static partial Regex NotAllowed();

    // Only same-site paths, so a crafted returnTo can't send someone to another site (as on the login page).
    private static string SafeReturnTo(string? value) =>
        value is { } path && path.StartsWith('/') && !path.StartsWith("//") && !path.StartsWith("/\\") ? path : "/";

    private static IResult Failed(string error) => Results.LocalRedirect($"/login?error={error}");
}

public record GoogleNonceResponse(string Nonce, string NonceToken);
public record GoogleTokenRequest(string? IdToken, string? NonceToken);
