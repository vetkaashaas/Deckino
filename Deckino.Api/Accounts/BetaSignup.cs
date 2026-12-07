namespace Deckino.Api.Accounts;

// A logged-in web user's request to join the Android closed beta on Google Play.
public class BetaSignup
{
    public Guid Id { get; set; }
    public Guid UserId { get; set; }
    public string GooglePlayEmail { get; set; } = "";
    public string? PhoneModel { get; set; }
    public DateTimeOffset CreatedAt { get; set; }
    public DateTimeOffset? InvitedAt { get; set; }
}
