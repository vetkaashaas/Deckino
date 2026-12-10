using Microsoft.AspNetCore.Identity;

namespace Deckino.Api.Accounts;

// A Deckino account. UserName is the public username; Email is private and never leaves the account endpoints.
public class User : IdentityUser<Guid>
{
    public DateTimeOffset CreatedAt { get; set; }
    public bool IsAdmin { get; set; } // set by hand in the database; opens /api/admin and the website's Admin page
    // Made by a Google/Apple sign-in with a username Deckino picked; the app and website ask once for their own.
    public bool PickUsername { get; set; }
    public DateTimeOffset? LastAppSignInAt { get; set; }
    public DateTimeOffset? BetaPromptDismissedAt { get; set; }
    public Guid? AvatarCardId { get; set; } // Scryfall printing ID whose art crop is the user's profile picture
    public double? AvatarX { get; set; } // 0..1 horizontal focal position in the art crop (default 0.5)
    public double? AvatarY { get; set; } // 0..1 vertical focal position in the art crop (default 0.5)
    public double? AvatarZoom { get; set; } // 1..4 zoom level over the cover fit (default 1.0)
}
