using Deckino.Api.Accounts;
using Deckino.Api.Catalogue;
using Deckino.Api.Data;
using Microsoft.AspNetCore.Http.HttpResults;
using Microsoft.EntityFrameworkCore;

namespace Deckino.Api.Decks;

// Public decks, for anyone: search, and a deck's page. A private deck is a 404, the same as one that doesn't exist.
// Owners appear by username only; email addresses never leave the account endpoints.
public static class PublicDeckEndpoints
{
    private const int PageSize = 24;
    private const int MaxPage = 1000;

    public static void MapPublicDeckEndpoints(this WebApplication app)
    {
        app.MapGet("/api/public/decks", SearchAsync);
        app.MapGet("/api/public/decks/{id:guid}", GetAsync);
    }

    // Name search (ILIKE, served by the trigram index on decks.name) and a format filter, newest updated first.
    private static async Task<PublicDeckSearchResult> SearchAsync(
        DeckinoDbContext db, string? q, string? format, int page = 1, CancellationToken ct = default)
    {
        page = Math.Clamp(page, 1, MaxPage);
        var pattern = $"%{CardEndpoints.EscapeLike(q?.Trim() ?? "")}%";
        var formatKey = format?.Trim().ToLowerInvariant() ?? "";
        var found = await db.Decks.AsNoTracking()
            .Where(d => d.IsPublic)
            .Where(d => formatKey == "" || d.Format == formatKey)
            .Where(d => EF.Functions.ILike(d.Name, pattern, @"\"))
            .Join(db.Users, d => d.OwnerId, u => u.Id, (d, u) => new { Deck = d, Owner = u.UserName!, u.AvatarCardId, u.AvatarX, u.AvatarY, u.AvatarZoom })
            .OrderByDescending(f => f.Deck.UpdatedAt).ThenBy(f => f.Deck.Id)
            .Skip((page - 1) * PageSize)
            .Take(PageSize + 1)
            .ToListAsync(ct);

        var shown = found.Take(PageSize).ToList();
        var cards = await DeckEndpoints.LoadCardsAsync(db, shown.SelectMany(f => f.Deck.Cards.Commander.Concat(f.Deck.Cards.Mainboard)), ct);
        var avatars = await AccountEndpoints.LoadAvatarUrlsAsync(shown.Select(f => f.AvatarCardId), db, ct);
        return new PublicDeckSearchResult(
            shown.Select(f =>
            {
                var avatarUrl = f.AvatarCardId is { } avatarId ? avatars.GetValueOrDefault(avatarId) : null;
                return new PublicDeckSummary(
                    DeckSummary.From(f.Deck, cards), f.Owner, avatarUrl,
                    AvatarCrop.From(avatarUrl, f.AvatarX, f.AvatarY, f.AvatarZoom));
            }).ToList(),
            found.Count > PageSize && page < MaxPage); // past MaxPage the same page would come again
    }

    private static async Task<Results<Ok<PublicDeck>, NotFound>> GetAsync(Guid id, DeckinoDbContext db, CancellationToken ct)
    {
        var found = await db.Decks.AsNoTracking()
            .Where(d => d.Id == id && d.IsPublic)
            .Join(db.Users, d => d.OwnerId, u => u.Id, (d, u) => new { Deck = d, Owner = u.UserName!, u.AvatarCardId, u.AvatarX, u.AvatarY, u.AvatarZoom })
            .FirstOrDefaultAsync(ct);
        if (found is null) return TypedResults.NotFound();
        var detail = await DeckEndpoints.DetailAsync(found.Deck, db, ct);
        var cards = await DeckEndpoints.LoadCardsAsync(db, found.Deck.Cards.Commander.Concat(found.Deck.Cards.Mainboard).Concat(found.Deck.Cards.Sideboard), ct);
        var ownerAvatarUrl = await AccountEndpoints.LoadAvatarUrlAsync(found.AvatarCardId, db, ct);
        var ownerAvatarCrop = AvatarCrop.From(ownerAvatarUrl, found.AvatarX, found.AvatarY, found.AvatarZoom);
        return TypedResults.Ok(new PublicDeck(detail, found.Owner, ownerAvatarUrl, ownerAvatarCrop, DeckLegality.Check(found.Deck.Format, found.Deck.Cards, cards)));
    }

    // A public deck and its owner's username, or null.
    internal static async Task<(Deck Deck, string Owner)?> FindAsync(DeckinoDbContext db, Guid id, CancellationToken ct)
    {
        var found = await db.Decks.AsNoTracking()
            .Where(d => d.Id == id && d.IsPublic)
            .Join(db.Users, d => d.OwnerId, u => u.Id, (d, u) => new { Deck = d, Owner = u.UserName! })
            .FirstOrDefaultAsync(ct);
        return found is null ? null : (found.Deck, found.Owner);
    }
}

public record PublicDeckSearchResult(List<PublicDeckSummary> Decks, bool HasMore);
public record PublicDeckSummary(DeckSummary Deck, string Owner, string? OwnerAvatarUrl, AvatarCrop? OwnerAvatarCrop);
public record PublicDeck(DeckDetail Deck, string Owner, string? OwnerAvatarUrl, AvatarCrop? OwnerAvatarCrop, List<string> Legality);
