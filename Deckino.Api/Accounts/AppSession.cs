namespace Deckino.Api.Accounts;

// A mobile app bearer session. Tracks the active refresh token (with a short grace window for flaky networks)
// so sign-out revokes both access and refresh tokens immediately and refresh-token reuse can be detected.
public class AppSession
{
    public Guid Id { get; set; }
    public Guid UserId { get; set; }
    public Guid CurrentTokenId { get; set; }
    public Guid? PreviousTokenId { get; set; }
    public DateTimeOffset? RotatedAt { get; set; }
    public DateTimeOffset CreatedAt { get; set; }
    public DateTimeOffset ExpiresAt { get; set; }
    public DateTimeOffset? RevokedAt { get; set; }
}
