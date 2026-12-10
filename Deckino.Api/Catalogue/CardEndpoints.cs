using Deckino.Api.Data;
using Deckino.Api.Decks;
using Microsoft.AspNetCore.Http.HttpResults;
using System.Runtime.CompilerServices;
using Microsoft.EntityFrameworkCore;

namespace Deckino.Api.Catalogue;

public static class CardEndpoints
{
    private const int PageSize = 60;
    private const int MaxPage = 1000; // keeps the OFFSET from overflowing
    private static readonly string[] ColorCodes = ["W", "U", "B", "R", "G"];

    public static void MapCardEndpoints(this WebApplication app)
    {
        app.MapGet("/api/cards", SearchAsync);
        app.MapGet("/api/cards/{id:guid}", GetAsync);
        app.MapGet("/api/cards/{id:guid}/printings", GetPrintingsAsync);
        app.MapGet("/api/cards/by-artwork", ByArtworkAsync);
        app.MapGet("/api/sets", GetSetsAsync);
        app.MapPost("/api/cards/tokens", TokensAsync);
    }

    // Name search grouped by Oracle card: one result per card, showing its default printing
    // (or, when filtering by set, its printing in that set). Tokens and art cards only with extras=true.
    // mv: a mana value, "7" meaning 7 or more. commander=true: Commander-legal cards that can lead a deck (or be its
    // Background); DeckLegality.CanBeCommander is the full rule. sort: name (default, best match first when
    // searching), mv, price (highest first, in the currency given: usd or eur) or newest. Best match: the exact name,
    // then whole words over partial ones, then the most played (EDHREC), so "bolt" finds Lightning Bolt first.
    // Browsing without a name or set leaves out cards not released yet (previews) and, unless filtering by type,
    // basic lands, which every set reprints.
    private static async Task<CardSearchResult> SearchAsync(
        DeckinoDbContext db, string? q, string? colors, string? type, string? set, int? mv, string? rarity,
        string? sort, string? currency, bool commander = false, bool extras = false, int page = 1, CancellationToken ct = default)
    {
        var name = q?.Trim() ?? "";
        var nameLike = EscapeLike(name);
        var typeLike = EscapeLike(type?.Trim() ?? "");
        var setCode = set?.Trim().ToLowerInvariant() ?? "";
        var wanted = (colors ?? "").ToUpperInvariant();
        var colorless = wanted.Contains('C');
        var wantedColors = ColorCodes.Where(c => wanted.Contains(c[0])).ToArray();
        page = Math.Clamp(page, 1, MaxPage);
        var offset = (page - 1) * PageSize;
        var manaValue = mv ?? -1;
        var rarityKey = rarity?.Trim().ToLowerInvariant() ?? "";
        var sortKey = sort?.Trim().ToLowerInvariant() ?? "";
        var euros = currency?.Trim().ToLowerInvariant() == "eur";

        var ids = await db.Database.SqlQuery<Guid>(
            $"""
             SELECT id AS "Value" FROM (
               SELECT DISTINCT ON (oracle_id) id, name, mana_value, released_at FROM cards
               -- Spelled out both ways, so without a set it plans as just is_default_printing: ix_cards_default_printing.
               WHERE ({setCode} = '' AND is_default_printing OR {setCode} <> '' AND set_code = {setCode})
                 AND ({name} = '' OR name ILIKE '%' || {nameLike} || '%' OR {name} <% name)
                 AND ({typeLike} = '' OR type_line ILIKE '%' || {typeLike} || '%')
                 AND ({name} <> '' OR {setCode} <> '' OR released_at <= CURRENT_DATE)
                 AND ({name} <> '' OR {typeLike} <> '' OR COALESCE(type_line, '') NOT LIKE 'Basic %')
                 AND colors @> {wantedColors}
                 AND (NOT {colorless} OR cardinality(colors) = 0)
                 AND ({extras} OR layout NOT IN ('token', 'double_faced_token', 'art_series', 'emblem'))
                 AND ({manaValue} < 0 OR mana_value = {manaValue} OR {manaValue} >= 7 AND mana_value >= 7)
                 AND ({rarityKey} = '' OR rarity = {rarityKey})
                 AND (NOT {commander} OR 'commander' = ANY(legal_formats) AND (
                   split_part(type_line, ' // ', 1) ILIKE '%Legendary%Creature%'
                   OR split_part(type_line, ' // ', 1) ILIKE '%Legendary%Background%'
                   OR oracle_text ILIKE '%can be your commander%'))
               ORDER BY oracle_id, is_missing_upstream, released_at DESC
             ) r JOIN card_prices USING (id) -- after DISTINCT ON: one price row per card, not per printing
             ORDER BY
               CASE WHEN {sortKey} = 'mv' THEN mana_value END,
               CASE WHEN {sortKey} = 'price' THEN CASE WHEN {euros} THEN eur ELSE usd END END DESC NULLS LAST,
               CASE WHEN {sortKey} = 'newest' THEN released_at END DESC,
               lower(name) = lower({name}) DESC, word_similarity({name}, name) DESC,
               CASE WHEN {name} <> '' THEN edhrec_rank END NULLS LAST, name ILIKE {nameLike} || '%' DESC, name, id
             LIMIT {PageSize + 1} OFFSET {offset}
             """).ToListAsync(ct);

        var pageIds = ids.Take(PageSize).ToList();
        var cards = await db.Cards.AsNoTracking().Where(c => pageIds.Contains(c.Id)).ToDictionaryAsync(c => c.Id, ct);
        return new CardSearchResult(pageIds.Select(id => CardSummary.From(cards[id])).ToList(), ids.Count > PageSize && page < MaxPage); // past MaxPage the same page would come again
    }

    private const int MaxTokenCards = 250; // a Commander deck with its maybeboard

    // The tokens (and emblems) a list of cards makes, one printing per token, by name: the playtest's token tray.
    // Card IDs rather than a deck, so it serves saved decks, public decks, unsaved drafts and pasted lists alike.
    // Tokens the catalogue doesn't have (digital-only printings) are left out.
    private static async Task<Results<Ok<List<DeckCard>>, ValidationProblem>> TokensAsync(
        TokensRequest request, DeckinoDbContext db, CancellationToken ct)
    {
        var ids = request.CardIds?.Distinct().ToList() ?? [];
        if (ids.Count > MaxTokenCards)
        {
            return TypedResults.ValidationProblem(new Dictionary<string, string[]> { ["cardIds"] = [$"Ask for at most {MaxTokenCards} cards."] });
        }
        var tokenIds = await db.Cards.Where(c => ids.Contains(c.Id)).SelectMany(c => c.TokenIds).Distinct().ToListAsync(ct);
        var tokens = await db.Cards.AsNoTracking().Where(c => tokenIds.Contains(c.Id)).ToListAsync(ct);
        return TypedResults.Ok(tokens
            .GroupBy(c => (c.OracleId, c.Name)) // a double-faced token's OracleId is its front face's, shared with the plain token
            .Select(g => g.OrderBy(c => c.IsMissingUpstream).ThenByDescending(c => c.ReleasedAt).First()) // never one Scryfall dropped
            .OrderBy(c => c.Name).ThenBy(c => c.Id)
            .Select(DeckCard.From)
            .ToList());
    }

    private static async Task<Results<Ok<CardDetail>, NotFound>> GetAsync(Guid id, DeckinoDbContext db, CancellationToken ct)
    {
        var card = await db.Cards.AsNoTracking().FirstOrDefaultAsync(c => c.Id == id, ct);
        if (card is null) return TypedResults.NotFound();

        var printings = await db.Cards
            .Where(c => c.OracleId == card.OracleId)
            .OrderByDescending(c => c.ReleasedAt).ThenBy(c => c.SetCode).ThenBy(c => c.CollectorNumber)
            .Select(c => new PrintingSummary(
                c.Id, c.SetCode, c.SetName, c.CollectorNumber, c.ReleasedAt, c.Lang, c.Price.Usd, c.Price.Eur, c.IsDefaultPrinting))
            .ToListAsync(ct);
        return TypedResults.Ok(CardDetail.From(card, printings));
    }

    // Every printing of the card with its front image (the faces' first for double-faced cards): the printing
    // picker's pictures. Apart from the card's details, which many pages load just to add a card.
    private static async Task<Results<Ok<List<PrintingDetail>>, NotFound>> GetPrintingsAsync(Guid id, DeckinoDbContext db, CancellationToken ct)
    {
        var oracleId = await db.Cards.Where(c => c.Id == id).Select(c => (Guid?)c.OracleId).FirstOrDefaultAsync(ct);
        if (oracleId is null) return TypedResults.NotFound();
        return TypedResults.Ok(await PicturedAsync(db.Cards
            .Where(c => c.OracleId == oracleId)
            .OrderByDescending(c => c.ReleasedAt).ThenBy(c => c.SetCode).ThenBy(c => c.CollectorNumber), ct));
    }

    // The printings a scanned card can be: the card's printings with the recognized artwork, the one to start on
    // first (chosen by the default-printing rule), then the rest in that rule's order. The card is named too, so an
    // artwork two cards share stays with the one recognized. No artwork, or one the catalogue doesn't have, gives
    // the card's default printing alone.
    private static async Task<Results<Ok<List<PrintingDetail>>, NotFound>> ByArtworkAsync(
        Guid oracleId, Guid? illustrationId, DeckinoDbContext db, CancellationToken ct)
    {
        var ids = illustrationId is { } artwork
            ? await db.Database.SqlQuery<Guid>(FormattableStringFactory.Create(
                $"SELECT id AS \"Value\" FROM cards WHERE oracle_id = {{0}} AND illustration_ids @> ARRAY[{{1}}] ORDER BY {CatalogueSync.DefaultPrintingOrder}",
                oracleId, artwork)).ToListAsync(ct)
            : [];
        if (ids.Count == 0)
            ids = await db.Cards.Where(c => c.OracleId == oracleId && c.IsDefaultPrinting).Select(c => c.Id).ToListAsync(ct);
        if (ids.Count == 0) return TypedResults.NotFound();
        var printings = await PicturedAsync(db.Cards.Where(c => ids.Contains(c.Id)), ct);
        return TypedResults.Ok(printings.OrderBy(p => ids.IndexOf(p.Id)).ToList());
    }

    // Printings with their front image (the first face's for double-faced cards), in the query's order.
    private static async Task<List<PrintingDetail>> PicturedAsync(IQueryable<Card> cards, CancellationToken ct)
    {
        var printings = await cards.AsNoTracking()
            .Select(c => new
            {
                c.Id, c.SetCode, c.SetName, c.CollectorNumber, c.ReleasedAt, c.Lang, c.Price, c.IsDefaultPrinting, c.Images, c.Faces,
                c.Rarity, c.Finishes, c.IllustrationIds, c.BannedFormats, c.GameChanger,
            })
            .ToListAsync(ct);
        return printings.Select(c => (c, images: c.Images ?? c.Faces.FirstOrDefault()?.Images)).Select(p => new PrintingDetail(
            p.c.Id, p.c.SetCode, p.c.SetName, p.c.CollectorNumber, p.c.ReleasedAt, p.c.Lang, p.c.Price.Usd, p.c.Price.Eur, p.c.IsDefaultPrinting,
            p.images?.Normal,
            p.c.Rarity, Codes.Finishes(p.c.Finishes), CardPrices.From(p.c.Price), p.c.IllustrationIds,
            p.images?.Small, p.c.BannedFormats, p.c.GameChanger, p.images?.ArtCrop)).ToList();
    }

    private static Task<List<SetSummary>> GetSetsAsync(DeckinoDbContext db, CancellationToken ct) =>
        db.Cards
            .GroupBy(c => new { c.SetCode, c.SetName })
            .Select(g => new { g.Key.SetCode, g.Key.SetName, Icon = g.Max(c => c.SetIcon), ReleasedAt = g.Max(c => c.ReleasedAt) })
            .OrderByDescending(s => s.ReleasedAt).ThenBy(s => s.SetName)
            .Select(s => new SetSummary(s.SetCode, s.SetName, s.Icon))
            .ToListAsync(ct);

    // Not for SQL injection (every value is already a parameter): inside an ILIKE pattern, % and _ are wildcards
    // even in a parameter, so a search for "_" would match everything. ILIKE rather than strpos() because only
    // ILIKE can use the trigram index (about 0.5 ms vs 55 ms on the full catalogue).
    internal static string EscapeLike(string value) =>
        value.Replace(@"\", @"\\").Replace("%", @"\%").Replace("_", @"\_");
}

public record TokensRequest(List<Guid>? CardIds);

public record CardSearchResult(List<CardSummary> Cards, bool HasMore);

public record CardSummary(
    Guid Id, string Name, string? ManaCost, decimal ManaValue, string? TypeLine, string SetCode, string SetName,
    string Rarity, string? Image, string? SmallImage, decimal? Usd, decimal? Eur, string? ArtCrop)
{
    public static CardSummary From(Card c) => new(
        c.Id, c.Name, c.ManaCost ?? c.Faces.FirstOrDefault()?.ManaCost, c.ManaValue, c.TypeLine, c.SetCode, c.SetName,
        c.Rarity, c.FrontImages?.Normal, c.FrontImages?.Small, c.Price.Usd, c.Price.Eur, c.FrontImages?.ArtCrop);
}

public record CardDetail(
    Guid Id, Guid OracleId, string Name, string? ManaCost, decimal ManaValue, string? TypeLine, string? OracleText,
    string? Power, string? Toughness, string? Loyalty, string? FlavorText, string[] Colors, string[] ColorIdentity,
    string SetCode, string SetName, string CollectorNumber, string Rarity, string? Artist, DateOnly ReleasedAt,
    string Lang, Finish[] Finishes, string? Image, string? SmallImage, List<string> Images, string? ArtCrop, List<CardFaceDetail> Faces, CardPrices Prices,
    int? SingletonCopies, bool CanBeCommander, Guid? IllustrationId, List<PrintingSummary> Printings,
    string[] BannedFormats, bool GameChanger)
{
    public static CardDetail From(Card c, List<PrintingSummary> printings) => new(
        c.Id, c.OracleId, c.Name, c.ManaCost, c.ManaValue, c.TypeLine, c.OracleText,
        c.Power, c.Toughness, c.Loyalty, c.FlavorText, c.Colors, c.ColorIdentity,
        c.SetCode, c.SetName, c.CollectorNumber, c.Rarity, c.Artist, c.ReleasedAt,
        c.Lang, Codes.Finishes(c.Finishes),
        c.FrontImages?.Normal,
        c.FrontImages?.Small,
        // One image, or one per face for double-faced cards.
        c.Images is { } images ? [images.Large] : c.Faces.Where(f => f.Images is not null).Select(f => f.Images!.Large).ToList(),
        c.FrontImages?.ArtCrop,
        c.Faces.Select(f => new CardFaceDetail(
            f.Name, f.ManaCost, f.TypeLine, f.OracleText, f.FlavorText, f.Power, f.Toughness, f.Loyalty)).ToList(),
        CardPrices.From(c.Price),
        DeckLegality.SingletonCopies(c), DeckLegality.CanBeCommander(c),
        c.IllustrationIds.Length > 0 ? c.IllustrationIds[0] : null, // as DeckCard's
        printings, c.BannedFormats, c.GameChanger);
}

public record CardFaceDetail(
    string Name, string? ManaCost, string? TypeLine, string? OracleText, string? FlavorText,
    string? Power, string? Toughness, string? Loyalty);

public record CardPrices(decimal? Usd, decimal? UsdFoil, decimal? UsdEtched, decimal? Eur, decimal? EurFoil)
{
    public static CardPrices From(CardPrice p) => new(p.Usd, p.UsdFoil, p.UsdEtched, p.Eur, p.EurFoil);
}

// A card's other printings, in CardDetail.
public record PrintingSummary(
    Guid Id, string SetCode, string SetName, string CollectorNumber, DateOnly ReleasedAt, string Lang,
    decimal? Usd, decimal? Eur, bool IsDefault);

// A printing with its picture and what a pick needs: /api/cards/{id}/printings and /api/cards/by-artwork.
public record PrintingDetail(
    Guid Id, string SetCode, string SetName, string CollectorNumber, DateOnly ReleasedAt, string Lang,
    decimal? Usd, decimal? Eur, bool IsDefault, string? Image,
    string Rarity, Finish[] Finishes, CardPrices Prices, Guid[] IllustrationIds, string? SmallImage,
    string[] BannedFormats, bool GameChanger, string? ArtCrop);

// Icon: the set symbol's file at svgs.scryfall.io/sets/<icon>.svg; null until the next catalogue sync.
public record SetSummary(string Code, string Name, string? Icon);
