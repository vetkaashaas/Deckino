using System.Security.Claims;
using Deckino.Api.Catalogue;
using Deckino.Api.Data;
using Deckino.Api.Decks;
using Microsoft.EntityFrameworkCore;

namespace Deckino.Api.Prices;

// A printing's prices from one day on, in their own currencies (never converted): a row only when they changed, so a
// day without one has the prices of the row before it. CatalogueSync writes them and keeps 90 days, plus the row
// before those that the window starts with.
public class CardPriceSnapshot
{
    public Guid ScryfallId { get; set; }
    public required string Provider { get; set; } // "scryfall": TCGplayer (USD), Cardmarket (EUR), MTGO (TIX)
    public DateOnly Date { get; set; }
    public decimal? Usd { get; set; }
    public decimal? UsdFoil { get; set; }
    public decimal? UsdEtched { get; set; }
    public decimal? Eur { get; set; }
    public decimal? EurFoil { get; set; }
    public decimal? Tix { get; set; }
}

public static class PriceEndpoints
{
    public const string Provider = "scryfall";
    public const int HistoryDays = 90;
    private const int MoverCount = 5;
    // ponytail: the market's top 100 each way, in pages of 20; rank more if people scroll that far.
    private const int MarketMoverCount = 100, MoverPageSize = 20;
    // ponytail: a flat floor keeps bulk cards' big percentages out; per rarity or by sales volume if junk gets through.
    private const decimal MarketFloor = 2m;

    public static void MapPriceEndpoints(this WebApplication app)
    {
        app.MapGet("/api/cards/{id:guid}/prices", HistoryAsync);
        app.MapGet("/api/collection/prices", CollectionAsync).RequireAuthorization();
        app.MapGet("/api/collection/movers", CollectionMoversAsync).RequireAuthorization();
        app.MapGet("/api/prices/movers", MarketAsync);
    }

    // The current price of a printing in a finish and currency. Every value Deckino shows goes through here (and
    // entryPrice in Deckino.Web/src/decks/deck.ts, its browser twin), so another provider plugs in at one place.
    // Scryfall has no EUR price for etched cards.
    public static decimal? Price(string finish, string currency, decimal? usd, decimal? usdFoil, decimal? usdEtched, decimal? eur, decimal? eurFoil) =>
        (currency, finish) switch
        {
            ("eur", "nonfoil") => eur,
            ("eur", "foil") => eurFoil,
            ("eur", _) => null,
            (_, "nonfoil") => usd,
            (_, "foil") => usdFoil,
            _ => usdEtched,
        };

    // One point per day for the last 90 days, oldest first, from the first day the printing had a price: each day has
    // the prices of the latest change on or before it, and today has today's. Days with no price at all are left out.
    private static async Task<List<PricePoint>> HistoryAsync(Guid id, DeckinoDbContext db, CancellationToken ct)
    {
        var today = DateOnly.FromDateTime(DateTime.UtcNow);
        var from = today.AddDays(-HistoryDays);
        var changes = await db.CardPriceSnapshots.AsNoTracking()
            .Where(s => s.ScryfallId == id && s.Provider == Provider && s.Date > from)
            .OrderBy(s => s.Date)
            .Select(s => new PricePoint(s.Date, s.Usd, s.UsdFoil, s.UsdEtched, s.Eur, s.EurFoil))
            .ToListAsync(ct);
        var before = await db.CardPriceSnapshots.AsNoTracking()
            .Where(s => s.ScryfallId == id && s.Provider == Provider && s.Date <= from)
            .OrderByDescending(s => s.Date)
            .Select(s => new PricePoint(from.AddDays(1), s.Usd, s.UsdFoil, s.UsdEtched, s.Eur, s.EurFoil))
            .FirstOrDefaultAsync(ct);
        var now = await db.Cards.AsNoTracking()
            .Where(c => c.Id == id)
            .Select(c => new PricePoint(today, c.Price.Usd, c.Price.UsdFoil, c.Price.UsdEtched, c.Price.Eur, c.Price.EurFoil))
            .FirstOrDefaultAsync(ct);

        var points = (before is null ? changes : changes.Prepend(before))
            .Where(p => p.Date < today)
            .Concat(now is null ? [] : [now])
            .ToList();
        var days = new List<PricePoint>();
        for (var i = 0; i < points.Count; i++)
        {
            var until = i + 1 < points.Count ? points[i + 1].Date : today.AddDays(1);
            if (points[i] is { Usd: null, UsdFoil: null, UsdEtched: null, Eur: null, EurFoil: null }) continue;
            for (var day = points[i].Date; day < until; day = day.AddDays(1)) days.Add(points[i] with { Date = day });
        }
        return days;
    }

    // The value of every card in the user's binders now and a week ago, and the cards that moved it most.
    private static async Task<CollectionPrices> CollectionAsync(
        ClaimsPrincipal user, DeckinoDbContext db, string? currency, CancellationToken ct)
    {
        var (money, value, change, costBasis, profit, trackedCount, movers) = await ValueAsync(user, db, currency, ct);
        var top = await HydrateMoversAsync(db, movers.Take(MoverCount).ToList(), ct);
        return new CollectionPrices(Codes.Parse<Currency>(money), value, change, top, costBasis, profit, trackedCount);
    }

    // Every card of the user's that moved this week, filterable and sortable, a page at a time.
    private static async Task<MoverPage> CollectionMoversAsync(
        ClaimsPrincipal user, DeckinoDbContext db, string? currency, int page = 1,
        string? q = null, string? sort = null, string? dir = null, CancellationToken ct = default)
    {
        var (money, _, _, _, _, _, movers) = await ValueAsync(user, db, currency, ct);
        IEnumerable<MoverRank> filtered = movers;
        var needle = q?.Trim();
        if (!string.IsNullOrEmpty(needle))
        {
            filtered = filtered.Where(m =>
                m.Name.Contains(needle, StringComparison.OrdinalIgnoreCase) ||
                m.SetName.Contains(needle, StringComparison.OrdinalIgnoreCase) ||
                m.SetCode.Contains(needle, StringComparison.OrdinalIgnoreCase));
        }

        var descending = dir == "desc" || (dir is null && sort != "name");
        var ordered = (sort switch
        {
            "change" => descending
                ? filtered.OrderByDescending(m => m.Change)
                : filtered.OrderBy(m => m.Change),
            "percent" => descending
                ? filtered.OrderByDescending(m => m.Percent)
                : filtered.OrderBy(m => m.Percent),
            "price" => descending
                ? filtered.OrderByDescending(m => m.Now)
                : filtered.OrderBy(m => m.Now),
            "name" => descending
                ? filtered.OrderByDescending(m => m.Name, StringComparer.OrdinalIgnoreCase)
                : filtered.OrderBy(m => m.Name, StringComparer.OrdinalIgnoreCase),
            _ => descending
                ? filtered.OrderByDescending(m => Math.Abs(m.Change))
                : filtered.OrderBy(m => Math.Abs(m.Change)),
        }).ThenBy(m => m.Name, StringComparer.OrdinalIgnoreCase).ThenBy(m => m.ScryfallId).ThenBy(m => m.Finish).ToList();

        var skip = (Math.Clamp(page, 1, ordered.Count / MoverPageSize + 1) - 1) * MoverPageSize;
        var slice = await HydrateMoversAsync(db, ordered.Skip(skip).Take(MoverPageSize).ToList(), ct);
        return new MoverPage(Codes.Parse<Currency>(money), slice, ordered.Count > skip + MoverPageSize);
    }

    private static MoverPage Page(Currency currency, List<PriceMover> movers, int page)
    {
        var skip = (Math.Clamp(page, 1, movers.Count / MoverPageSize + 1) - 1) * MoverPageSize;
        return new MoverPage(currency, movers.Skip(skip).Take(MoverPageSize).ToList(), movers.Count > skip + MoverPageSize);
    }

    private readonly record struct MoverRank(
        Guid ScryfallId, string Name, string SetName, string SetCode, Finish Finish, int Count, decimal Before, decimal Now, decimal Change, decimal Percent);

    private static async Task<List<PriceMover>> HydrateMoversAsync(
        DeckinoDbContext db, List<MoverRank> slice, CancellationToken ct)
    {
        if (slice.Count == 0) return [];
        var ids = slice.Select(m => m.ScryfallId).Distinct().ToList();
        var cards = await db.Cards.AsNoTracking().Where(c => ids.Contains(c.Id)).ToDictionaryAsync(c => c.Id, ct);
        return slice.Select(m => new PriceMover(DeckCard.From(cards[m.ScryfallId]), m.Finish, m.Count, m.Before, m.Now, m.Change, m.Percent)).ToList();
    }

    // A card counts in the change only when it has a price on both days.
    // Projects only Id, Name and Prices across the whole collection (avoiding loading thousands of full Card JSONB
    // rows), then hydrates only the top 5 or requested page of 20 movers.
    private static async Task<(string Money, decimal Value, decimal Change, decimal CostBasis, decimal Profit, int TrackedCount, List<MoverRank> Movers)> ValueAsync(
        ClaimsPrincipal user, DeckinoDbContext db, string? currency, CancellationToken ct)
    {
        var ownerId = Guid.Parse(user.FindFirstValue(ClaimTypes.NameIdentifier)!);
        var money = currency == "eur" ? "eur" : "usd";
        var owned = await db.BinderCards.AsNoTracking()
            .Where(c => db.Binders.Any(b => b.Id == c.BinderId && b.OwnerId == ownerId))
            .GroupBy(c => new { c.ScryfallId, c.Finish })
            .Select(g => new
            {
                g.Key.ScryfallId,
                g.Key.Finish,
                Count = g.Count(),
                TrackedCount = g.Count(c => c.PurchasePrice != null && c.PurchaseCurrency == money),
                CostBasis = g.Where(c => c.PurchasePrice != null && c.PurchaseCurrency == money).Sum(c => c.PurchasePrice!.Value),
            })
            .ToListAsync(ct);
        if (owned.Count == 0) return (money, 0, 0, 0, 0, 0, []);

        var ids = owned.Select(o => o.ScryfallId).Distinct().ToList();
        var cards = await db.Cards.AsNoTracking()
            .Where(c => ids.Contains(c.Id))
            .Select(c => new
            {
                c.Id,
                c.Name,
                c.SetName,
                c.SetCode,
                c.Price.Usd,
                c.Price.UsdFoil,
                c.Price.UsdEtched,
                c.Price.Eur,
                c.Price.EurFoil,
            })
            .ToDictionaryAsync(c => c.Id, ct);

        // Each printing's price a week ago: its latest change on or before then. One index lookup per printing, rather
        // than reading its whole history up to then (what LINQ's GroupBy + First becomes).
        var weekAgo = DateOnly.FromDateTime(DateTime.UtcNow).AddDays(-7);
        var then = await db.CardPriceSnapshots.FromSql(
                $"""
                 SELECT s.* FROM unnest({ids.ToArray()}) AS owned(id) CROSS JOIN LATERAL (
                   SELECT * FROM card_price_snapshots s
                   WHERE s.scryfall_id = owned.id AND s.provider = {Provider} AND s.date <= {weekAgo}
                   ORDER BY s.date DESC LIMIT 1) s
                 """)
            .AsNoTracking()
            .ToDictionaryAsync(s => s.ScryfallId, ct);

        decimal value = 0, change = 0, costBasis = 0, trackedValue = 0;
        var trackedCount = 0;
        var movers = new List<MoverRank>();
        foreach (var o in owned)
        {
            var c = cards[o.ScryfallId];
            var now = Price(o.Finish, money, c.Usd, c.UsdFoil, c.UsdEtched, c.Eur, c.EurFoil);
            if (now is null) continue;
            value += now.Value * o.Count;
            if (o.TrackedCount > 0)
            {
                trackedCount += o.TrackedCount;
                costBasis += o.CostBasis;
                trackedValue += now.Value * o.TrackedCount;
            }
            if (!then.TryGetValue(o.ScryfallId, out var s)) continue;
            var before = Price(o.Finish, money, s.Usd, s.UsdFoil, s.UsdEtched, s.Eur, s.EurFoil);
            if (before is null or 0 || before == now) continue;
            change += (now.Value - before.Value) * o.Count;
            movers.Add(new MoverRank(o.ScryfallId, c.Name, c.SetName, c.SetCode, Codes.Parse<Finish>(o.Finish), o.Count, before.Value, now.Value,
                (now.Value - before.Value) * o.Count, Math.Round((now.Value - before.Value) / before.Value * 100, 1)));
        }
        return (money, value, change, costBasis, trackedValue - costBasis, trackedCount, movers.OrderByDescending(m => Math.Abs(m.Change))
            .ThenBy(m => m.Name).ThenBy(m => m.ScryfallId).ThenBy(m => m.Finish).ToList()); // the same order for every page
    }

    // The whole market's biggest moves this week, a page at a time, rising or falling. The same for everyone, so kept in
    // memory per currency and worked out again by CatalogueSync after every check (RefreshMarketAsync): requests never
    // wait for it, except the first ones before the startup check has finished, which wait for the same load.
    private static readonly Lock MarketGate = new();
    private static readonly Dictionary<string, Task<MarketMovers>> Market = [];
    private static readonly string[] MarketCurrencies = ["usd", "eur"];

    // The new movers replace the old only once worked out, so requests meanwhile keep getting the old ones.
    public static async Task RefreshMarketAsync(IServiceScopeFactory scopes, CancellationToken ct)
    {
        var today = DateOnly.FromDateTime(DateTime.UtcNow);
        foreach (var money in MarketCurrencies)
        {
            var movers = await LoadMarketAsync(scopes, money, today, ct);
            lock (MarketGate) Market[money] = Task.FromResult(movers);
        }
    }

    // Development only: price history was rewritten (E2E), so the next request works the movers out again.
    public static void ForgetMarket()
    {
        lock (MarketGate) Market.Clear();
    }

    private static async Task<MoverPage> MarketAsync(
        IServiceScopeFactory scopes, string? currency, bool falling = false, int page = 1, CancellationToken ct = default)
    {
        var market = await LoadedMarketAsync(scopes, currency).WaitAsync(ct);
        var movers = falling ? market.Falling : market.Rising;
        return Page(market.Currency, movers, page);
    }

    private static Task<MarketMovers> LoadedMarketAsync(IServiceScopeFactory scopes, string? currency)
    {
        var money = currency == "eur" ? "eur" : "usd";
        lock (MarketGate)
        {
            // Not loaded yet, a failed load, or nothing found (no price history from a week ago yet): this request loads.
            if (!Market.TryGetValue(money, out var movers) || movers.IsFaulted
                || movers is { IsCompletedSuccessfully: true, Result: { Rising.Count: 0, Falling.Count: 0 } })
                Market[money] = movers = LoadMarketAsync(scopes, money, DateOnly.FromDateTime(DateTime.UtcNow));
            return movers;
        }
    }

    // Nonfoil prices now against each card's latest change on or before a week ago, for cards worth MarketFloor or more
    // on both days. Only each card's default printing: promos, Secret Lairs and foreign printings sell too rarely for
    // their prices to mean much. Percent ranks them, so a $2 card that doubled beats a $500 one that rose $20.
    // No token from requests: they share the load, and it must not stop when the one that started it ends.
    private static async Task<MarketMovers> LoadMarketAsync(
        IServiceScopeFactory scopes, string money, DateOnly today, CancellationToken ct = default)
    {
        await using var scope = scopes.CreateAsyncScope();
        var db = scope.ServiceProvider.GetRequiredService<DeckinoDbContext>();
        var weekAgo = today.AddDays(-7);
        // No history from a week ago yet (a new database): skip the scan below, which every request retries until then.
        if (!await db.CardPriceSnapshots.AnyAsync(s => s.Provider == Provider && s.Date <= weekAgo, ct))
            return new MarketMovers(Codes.Parse<Currency>(money), [], []);
        var euros = money == "eur";
        var rows = (await db.Cards.AsNoTracking()
            .Where(c => c.IsDefaultPrinting)
            .Select(c => new
            {
                c.Id,
                Now = euros ? c.Price.Eur : c.Price.Usd,
                Before = db.CardPriceSnapshots
                    .Where(s => s.ScryfallId == c.Id && s.Provider == Provider && s.Date <= weekAgo)
                    .OrderByDescending(s => s.Date)
                    .Select(s => euros ? s.Eur : s.Usd)
                    .FirstOrDefault(),
            })
            .Where(r => r.Now >= MarketFloor)
            .ToListAsync(ct))
            // Here, not in SQL: there EF would repeat the history lookup once per use of Before.
            .Where(r => r.Before >= MarketFloor && r.Now != r.Before);
        var moved = rows
            .Select(r => (r.Id, Before: r.Before!.Value, Now: r.Now!.Value,
                Percent: Math.Round((r.Now!.Value - r.Before!.Value) / r.Before!.Value * 100, 1)))
            .ToList();
        var rising = moved.Where(r => r.Percent > 0).OrderByDescending(r => r.Percent).Take(MarketMoverCount).ToList();
        var falling = moved.Where(r => r.Percent < 0).OrderBy(r => r.Percent).Take(MarketMoverCount).ToList();

        var ids = rising.Concat(falling).Select(r => r.Id).ToList();
        var cards = await db.Cards.AsNoTracking().Where(c => ids.Contains(c.Id)).ToDictionaryAsync(c => c.Id, ct);
        PriceMover Mover((Guid Id, decimal Before, decimal Now, decimal Percent) r) =>
            new(DeckCard.From(cards[r.Id]), Finish.Nonfoil, 1, r.Before, r.Now, r.Now - r.Before, r.Percent);
        return new MarketMovers(Codes.Parse<Currency>(money), rising.Select(Mover).ToList(), falling.Select(Mover).ToList());
    }
}

public record PricePoint(DateOnly Date, decimal? Usd, decimal? UsdFoil, decimal? UsdEtched, decimal? Eur, decimal? EurFoil);
public record CollectionPrices(
    Currency Currency, decimal Value, decimal WeekChange, List<PriceMover> Movers,
    decimal CostBasis = 0, decimal Profit = 0, int TrackedCount = 0);
public record MarketMovers(Currency Currency, List<PriceMover> Rising, List<PriceMover> Falling);
public record MoverPage(Currency Currency, List<PriceMover> Movers, bool HasMore);
public record PriceMover(DeckCard Card, Finish Finish, int Count, decimal Before, decimal Now, decimal Change, decimal Percent);
