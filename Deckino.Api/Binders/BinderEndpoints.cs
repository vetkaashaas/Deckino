using System.Security.Claims;
using Deckino.Api.Accounts;
using Deckino.Api.Catalogue;
using Deckino.Api.Data;
using Deckino.Api.Decks;
using Microsoft.AspNetCore.Http.HttpResults;
using Microsoft.EntityFrameworkCore;

namespace Deckino.Api.Binders;

// The signed-in user's binders and their physical cards. Every query filters on the owner, so another user's
// binder is a 404. GET /api/public/binders/{id} is the one anonymous read, and only for public binders.
public static class BinderEndpoints
{
    public static readonly string[] Languages = ["en", "es", "fr", "de", "it", "pt", "ja", "ko", "ru", "zhs", "zht", "ph"];
    private const int MaxNameLength = 100;
    private const int MaxNotesLength = 500;
    private const int MaxCopies = 100; // per "add N copies"
    private const int MaxCardsPerBinder = 10_000;

    public static void MapBinderEndpoints(this WebApplication app)
    {
        var binders = app.MapGroup("/api/binders").RequireAuthorization();
        binders.MapGet("", ListAsync);
        binders.MapPost("", CreateAsync);
        binders.MapPost("/import", ImportAsync);
        binders.MapGet("/{id:guid}", GetAsync);
        binders.MapPut("/{id:guid}", UpdateAsync);
        binders.MapDelete("/{id:guid}", DeleteAsync);
        binders.MapPost("/{id:guid}/cards", AddCardsAsync);
        binders.MapPost("/{id:guid}/cards/batch", AddManyCardsAsync);
        binders.MapPost("/{id:guid}/cards/remove", RemoveCardsAsync);
        binders.MapPut("/{id:guid}/cards/{cardId:guid}", UpdateCardAsync);
        binders.MapDelete("/{id:guid}/cards/{cardId:guid}", DeleteCardAsync);
        binders.MapPost("/{id:guid}/cards/move", MoveCardsAsync);

        var collection = app.MapGroup("/api/collection").RequireAuthorization();
        collection.MapGet("/cards", ListCollectionCardsAsync);
        collection.MapPost("/cards/move", MoveCollectionCardsAsync);

        app.MapPost("/api/decks/{id:guid}/copy-to-binder", CopyDeckToBinderAsync).RequireAuthorization();

        app.MapGet("/api/public/binders/{id:guid}", GetPublicAsync);
    }

    private static async Task<List<BinderSummary>> ListAsync(ClaimsPrincipal user, DeckinoDbContext db, string? currency, CancellationToken ct)
    {
        var ownerId = OwnerId(user);
        var money = currency == "eur" ? "eur" : "usd";
        var binders = await db.Binders.AsNoTracking()
            .Where(b => b.OwnerId == ownerId)
            .OrderByDescending(b => b.UpdatedAt)
            .Select(b => new
            {
                Binder = b,
                Count = db.BinderCards.Count(c => c.BinderId == b.Id),
                Cover = db.BinderCards.Where(c => c.BinderId == b.Id).OrderBy(c => c.CreatedAt).Select(c => (Guid?)c.ScryfallId).FirstOrDefault(),
            })
            .ToListAsync(ct);
        var coverIds = binders.Where(b => b.Cover is not null).Select(b => b.Cover!.Value).Distinct().ToList();
        var covers = await db.Cards.AsNoTracking().Where(c => coverIds.Contains(c.Id)).ToDictionaryAsync(c => c.Id, ct);

        // Value: copies per printing and finish, priced like the collection (PriceEndpoints.Price).
        var owned = await db.BinderCards
            .Where(c => db.Binders.Any(b => b.Id == c.BinderId && b.OwnerId == ownerId))
            .GroupBy(c => new { c.BinderId, c.ScryfallId, c.Finish })
            .Select(g => new { g.Key.BinderId, g.Key.ScryfallId, g.Key.Finish, Count = g.Count() })
            .ToListAsync(ct);
        var printingIds = owned.Select(o => o.ScryfallId).Distinct().ToList();
        var prices = await db.Cards.AsNoTracking().Where(c => printingIds.Contains(c.Id))
            .Select(c => new { c.Id, c.Price.Usd, c.Price.UsdFoil, c.Price.UsdEtched, c.Price.Eur, c.Price.EurFoil })
            .ToDictionaryAsync(c => c.Id, ct);
        var values = owned.GroupBy(o => o.BinderId).ToDictionary(g => g.Key, g => g.Sum(o =>
        {
            var p = prices[o.ScryfallId];
            return (Prices.PriceEndpoints.Price(o.Finish, money, p.Usd, p.UsdFoil, p.UsdEtched, p.Eur, p.EurFoil) ?? 0) * o.Count;
        }));

        return binders.Select(b =>
        {
            var cover = b.Cover is { } coverId ? covers[coverId].FrontImages : null;
            return new BinderSummary(
                b.Binder.Id, b.Binder.Name, b.Binder.IsPublic, b.Binder.IsSelling, b.Count,
                cover?.ArtCrop ?? cover?.Normal, b.Binder.UpdatedAt, values.GetValueOrDefault(b.Binder.Id));
        }).ToList();
    }

    private static async Task<Results<Created<BinderDetail>, ValidationProblem>> CreateAsync(
        SaveBinderRequest request, ClaimsPrincipal user, DeckinoDbContext db, CancellationToken ct)
    {
        var name = request.Name?.Trim() ?? "";
        if (name.Length is 0 or > MaxNameLength) return NameError();

        var now = DateTimeOffset.UtcNow;
        var binder = new Binder
        {
            OwnerId = OwnerId(user),
            Name = name,
            IsPublic = request.IsPublic ?? false,
            IsSelling = request.IsSelling ?? false,
            CreatedAt = now,
            UpdatedAt = now,
        };
        db.Binders.Add(binder);
        await db.SaveChangesAsync(ct);
        return TypedResults.Created($"/api/binders/{binder.Id}", await DetailAsync(binder, db, ct));
    }

    // A new binder with many cards at once (a reviewed import), all or nothing.
    private static async Task<Results<Created<BinderDetail>, ValidationProblem>> ImportAsync(
        ImportBinderRequest request, ClaimsPrincipal user, DeckinoDbContext db, CancellationToken ct)
    {
        var name = request.Name?.Trim() ?? "";
        if (name.Length is 0 or > MaxNameLength) return NameError();
        var cards = request.Cards ?? [];
        if (cards.Count == 0 || cards.Any(c => c?.Card is null)) return CardsError("Choose the cards to import.");
        if (cards.Any(c => c!.Copies is < 1 or > 999)) return CardsError("Each line needs 1 to 999 copies.");
        if (cards.Sum(c => c!.Copies) > MaxCardsPerBinder) return CardsError($"A binder holds at most {MaxCardsPerBinder} cards.");

        var ids = cards.Select(c => c!.Card!.ScryfallId).Distinct().ToList();
        var finishes = await db.Cards.Where(c => ids.Contains(c.Id)).ToDictionaryAsync(c => c.Id, c => c.Finishes, ct);
        var problems = cards.Select((c, i) => (Line: i + 1, Error: CheckCard(c!.Card!, finishes))).Where(p => p.Error is not null)
            .Select(p => $"Card {p.Line}: {p.Error}").Take(20).ToArray();
        if (problems.Length > 0) return TypedResults.ValidationProblem(new Dictionary<string, string[]> { ["cards"] = problems });

        var now = DateTimeOffset.UtcNow;
        var binder = new Binder { OwnerId = OwnerId(user), Name = name, CreatedAt = now, UpdatedAt = now };
        db.Binders.Add(binder);
        foreach (var item in cards)
        {
            for (var i = 0; i < item!.Copies; i++)
            {
                var card = new BinderCard { BinderId = binder.Id, Condition = "", Finish = "", Language = "", CreatedAt = now, UpdatedAt = now };
                Apply(card, item.Card!);
                db.BinderCards.Add(card);
            }
        }
        await db.SaveChangesAsync(ct);
        return TypedResults.Created($"/api/binders/{binder.Id}", await DetailAsync(binder, db, ct));
    }

    private static ValidationProblem CardsError(string message) =>
        TypedResults.ValidationProblem(new Dictionary<string, string[]> { ["cards"] = [message] });

    // The same rules as ValidateCardAsync, against finishes already loaded.
    private static string? CheckCard(BinderCardRequest card, Dictionary<Guid, string[]> finishes)
    {
        if (!finishes.TryGetValue(card.ScryfallId, out var offered)) return "that card doesn't exist.";
        if (card.Finish is not { } finish || !offered.Contains(finish.Code())) return "this printing doesn't come in that finish.";
        if (card.Condition is null) return "choose a condition.";
        if (!Languages.Contains(card.Language)) return "choose a language.";
        if (card.Notes?.Trim().Length > MaxNotesLength) return $"notes use at most {MaxNotesLength} characters.";
        if (card.PurchasePrice is < 0 or > 999_999.99m) return "use a purchase price between 0 and 999,999.99.";
        return null;
    }

    private static async Task<Results<Ok<BinderDetail>, NotFound>> GetAsync(
        Guid id, ClaimsPrincipal user, DeckinoDbContext db, CancellationToken ct)
    {
        var binder = await FindAsync(db, id, user, ct);
        return binder is null ? TypedResults.NotFound() : TypedResults.Ok(await DetailAsync(binder, db, ct));
    }

    // Name, public and selling. Fields left out of the request keep their value.
    private static async Task<Results<Ok<BinderDetail>, NotFound, ValidationProblem>> UpdateAsync(
        Guid id, SaveBinderRequest request, ClaimsPrincipal user, DeckinoDbContext db, CancellationToken ct)
    {
        var binder = await FindAsync(db, id, user, ct);
        if (binder is null) return TypedResults.NotFound();
        if (request.Name is not null)
        {
            var name = request.Name.Trim();
            if (name.Length is 0 or > MaxNameLength) return NameError();
            binder.Name = name;
        }
        binder.IsPublic = request.IsPublic ?? binder.IsPublic;
        binder.IsSelling = request.IsSelling ?? binder.IsSelling;
        binder.UpdatedAt = DateTimeOffset.UtcNow;
        await db.SaveChangesAsync(ct);
        return TypedResults.Ok(await DetailAsync(binder, db, ct));
    }

    private static async Task<Results<NoContent, NotFound>> DeleteAsync(
        Guid id, ClaimsPrincipal user, DeckinoDbContext db, CancellationToken ct)
    {
        var ownerId = OwnerId(user);
        var deleted = await db.Binders.Where(b => b.Id == id && b.OwnerId == ownerId).ExecuteDeleteAsync(ct);
        return deleted == 0 ? TypedResults.NotFound() : TypedResults.NoContent();
    }

    // Adds Copies identical physical cards.
    private static async Task<Results<Ok<BinderDetail>, NotFound, ValidationProblem>> AddCardsAsync(
        Guid id, AddBinderCardsRequest request, ClaimsPrincipal user, DeckinoDbContext db, CancellationToken ct)
    {
        var binder = await FindAsync(db, id, user, ct);
        if (binder is null) return TypedResults.NotFound();

        var errors = await ValidateCardAsync(request.Card, db, ct);
        if (request.Copies is < 1 or > MaxCopies) errors["copies"] = [$"Add 1 to {MaxCopies} copies at a time."];
        else if (await db.BinderCards.CountAsync(c => c.BinderId == id, ct) + request.Copies > MaxCardsPerBinder)
        {
            errors["copies"] = [$"A binder holds at most {MaxCardsPerBinder} cards."];
        }
        if (errors.Count > 0) return TypedResults.ValidationProblem(errors);

        var now = DateTimeOffset.UtcNow;
        for (var i = 0; i < request.Copies; i++)
        {
            var card = new BinderCard { BinderId = id, Condition = "", Finish = "", Language = "", CreatedAt = now, UpdatedAt = now };
            Apply(card, request.Card!);
            db.BinderCards.Add(card);
        }
        binder.UpdatedAt = now;
        await db.SaveChangesAsync(ct);
        return TypedResults.Ok(await DetailAsync(binder, db, ct));
    }

    // Many different cards at once (the app's scan tray), all or nothing. Returns the new cards' ids too, for undo.
    private static async Task<Results<Ok<AddedBinderCards>, NotFound, ValidationProblem>> AddManyCardsAsync(
        Guid id, AddManyBinderCardsRequest request, ClaimsPrincipal user, DeckinoDbContext db, CancellationToken ct)
    {
        var binder = await FindAsync(db, id, user, ct);
        if (binder is null) return TypedResults.NotFound();
        var lines = request.Cards ?? [];
        if (lines.Count == 0 || lines.Any(c => c?.Card is null)) return CardsError("Choose the cards to add.");
        if (lines.Count > MaxCardsPerBinder) return CardsError($"A binder holds at most {MaxCardsPerBinder} cards.");
        if (lines.Any(c => c!.Copies is < 1 or > MaxCopies)) return CardsError($"Add 1 to {MaxCopies} copies of a card at a time.");
        if (await db.BinderCards.CountAsync(c => c.BinderId == id, ct) + lines.Sum(c => c!.Copies) > MaxCardsPerBinder)
        {
            return CardsError($"A binder holds at most {MaxCardsPerBinder} cards.");
        }

        var ids = lines.Select(c => c!.Card!.ScryfallId).Distinct().ToList();
        var finishes = await db.Cards.Where(c => ids.Contains(c.Id)).ToDictionaryAsync(c => c.Id, c => c.Finishes, ct);
        var problems = lines.Select((c, i) => (Line: i + 1, Error: CheckCard(c!.Card!, finishes))).Where(p => p.Error is not null)
            .Select(p => $"Card {p.Line}: {p.Error}").Take(20).ToArray();
        if (problems.Length > 0) return TypedResults.ValidationProblem(new Dictionary<string, string[]> { ["cards"] = problems });

        var now = DateTimeOffset.UtcNow;
        var added = new List<BinderCard>();
        foreach (var line in lines)
        {
            for (var i = 0; i < line!.Copies; i++)
            {
                var card = new BinderCard { BinderId = id, Condition = "", Finish = "", Language = "", CreatedAt = now, UpdatedAt = now };
                Apply(card, line.Card!);
                added.Add(card);
            }
        }
        db.BinderCards.AddRange(added);
        binder.UpdatedAt = now;
        await db.SaveChangesAsync(ct); // one transaction
        return TypedResults.Ok(new AddedBinderCards(await DetailAsync(binder, db, ct), added.Select(c => c.Id).ToList()));
    }

    // Removes several of this binder's cards (a selection, or undoing an add), all or nothing.
    private static async Task<Results<Ok<BinderDetail>, NotFound, ValidationProblem>> RemoveCardsAsync(
        Guid id, RemoveBinderCardsRequest request, ClaimsPrincipal user, DeckinoDbContext db, CancellationToken ct)
    {
        var binder = await FindAsync(db, id, user, ct);
        if (binder is null) return TypedResults.NotFound();
        var ids = (request.CardIds ?? []).Distinct().ToList();
        if (ids.Count is 0 or > MaxCardsPerBinder)
        {
            return TypedResults.ValidationProblem(new Dictionary<string, string[]> { ["cardIds"] = ["Choose the cards to remove."] });
        }

        await using var transaction = await db.Database.BeginTransactionAsync(ct);
        var removed = await db.BinderCards.Where(c => c.BinderId == id && ids.Contains(c.Id)).ExecuteDeleteAsync(ct);
        if (removed != ids.Count) return TypedResults.NotFound(); // some card isn't in this binder: the transaction rolls back
        binder.UpdatedAt = DateTimeOffset.UtcNow;
        await db.SaveChangesAsync(ct);
        await transaction.CommitAsync(ct);
        return TypedResults.Ok(await DetailAsync(binder, db, ct));
    }

    private static async Task<Results<Ok<BinderDetail>, NotFound, ValidationProblem>> UpdateCardAsync(
        Guid id, Guid cardId, BinderCardRequest request, ClaimsPrincipal user, DeckinoDbContext db, CancellationToken ct)
    {
        var binder = await FindAsync(db, id, user, ct);
        var card = binder is null ? null : await db.BinderCards.FirstOrDefaultAsync(c => c.Id == cardId && c.BinderId == id, ct);
        if (card is null) return TypedResults.NotFound();

        var errors = await ValidateCardAsync(request, db, ct);
        if (errors.Count > 0) return TypedResults.ValidationProblem(errors);
        Apply(card, request);
        card.UpdatedAt = binder!.UpdatedAt = DateTimeOffset.UtcNow;
        await db.SaveChangesAsync(ct);
        return TypedResults.Ok(await DetailAsync(binder, db, ct));
    }

    private static async Task<Results<Ok<BinderDetail>, NotFound>> DeleteCardAsync(
        Guid id, Guid cardId, ClaimsPrincipal user, DeckinoDbContext db, CancellationToken ct)
    {
        var binder = await FindAsync(db, id, user, ct);
        if (binder is null || await db.BinderCards.Where(c => c.Id == cardId && c.BinderId == id).ExecuteDeleteAsync(ct) == 0)
        {
            return TypedResults.NotFound();
        }
        binder.UpdatedAt = DateTimeOffset.UtcNow;
        await db.SaveChangesAsync(ct);
        return TypedResults.Ok(await DetailAsync(binder, db, ct));
    }

    // Moves cards from this binder into another of the user's binders, all or nothing. Returns this binder.
    private static async Task<Results<Ok<BinderDetail>, NotFound, ValidationProblem>> MoveCardsAsync(
        Guid id, MoveBinderCardsRequest request, ClaimsPrincipal user, DeckinoDbContext db, CancellationToken ct)
    {
        var binder = await FindAsync(db, id, user, ct);
        var target = request.ToBinderId is { } toId ? await FindAsync(db, toId, user, ct) : null;
        if (binder is null || target is null) return TypedResults.NotFound();

        var ids = (request.CardIds ?? []).Distinct().ToList();
        if (ids.Count == 0 || target.Id == binder.Id)
        {
            return TypedResults.ValidationProblem(new Dictionary<string, string[]> { ["cardIds"] = ["Choose cards and another binder."] });
        }
        if (await db.BinderCards.CountAsync(c => c.BinderId == target.Id, ct) + ids.Count > MaxCardsPerBinder)
        {
            return TypedResults.ValidationProblem(new Dictionary<string, string[]> { ["cardIds"] = [$"A binder holds at most {MaxCardsPerBinder} cards."] });
        }

        await using var transaction = await db.Database.BeginTransactionAsync(ct);
        var now = DateTimeOffset.UtcNow;
        var moved = await db.BinderCards
            .Where(c => c.BinderId == id && ids.Contains(c.Id))
            .ExecuteUpdateAsync(s => s.SetProperty(c => c.BinderId, target.Id).SetProperty(c => c.UpdatedAt, now), ct);
        if (moved != ids.Count) return TypedResults.NotFound(); // some card isn't in this binder: the transaction rolls back
        binder.UpdatedAt = target.UpdatedAt = now;
        await db.SaveChangesAsync(ct);
        await transaction.CommitAsync(ct);
        return TypedResults.Ok(await DetailAsync(binder, db, ct));
    }

    // Moves cards from any of the user's binders into another binder, all or nothing.
    private static async Task<Results<Ok<MovedCollectionCards>, NotFound, ValidationProblem>> MoveCollectionCardsAsync(
        MoveCollectionCardsRequest request, ClaimsPrincipal user, DeckinoDbContext db, CancellationToken ct)
    {
        var ownerId = OwnerId(user);
        var target = request.ToBinderId is { } toId ? await FindAsync(db, toId, user, ct) : null;
        if (target is null) return TypedResults.NotFound();

        var ids = (request.CardIds ?? []).Distinct().ToList();
        if (ids.Count is 0 or > MaxCardsPerBinder)
        {
            return TypedResults.ValidationProblem(new Dictionary<string, string[]> { ["cardIds"] = [$"Choose 1 to {MaxCardsPerBinder} cards to move."] });
        }

        await using var transaction = await db.Database.BeginTransactionAsync(ct);
        var owned = await db.BinderCards.AsNoTracking()
            .Where(c => ids.Contains(c.Id) && db.Binders.Any(b => b.Id == c.BinderId && b.OwnerId == ownerId))
            .Select(c => new { c.Id, c.BinderId })
            .ToListAsync(ct);
        if (owned.Count != ids.Count) return TypedResults.NotFound();

        var toMove = owned.Where(c => c.BinderId != target.Id).ToList();
        if (toMove.Count == 0) return TypedResults.Ok(new MovedCollectionCards(0, target.Id));

        if (await db.BinderCards.CountAsync(c => c.BinderId == target.Id, ct) + toMove.Count > MaxCardsPerBinder)
        {
            return TypedResults.ValidationProblem(new Dictionary<string, string[]> { ["cardIds"] = [$"A binder holds at most {MaxCardsPerBinder} cards."] });
        }

        var moveIds = toMove.Select(c => c.Id).ToList();
        var sourceBinderIds = toMove.Select(c => c.BinderId).Distinct().ToList();
        var now = DateTimeOffset.UtcNow;
        var moved = await db.BinderCards
            .Where(c => moveIds.Contains(c.Id) && db.Binders.Any(b => b.Id == c.BinderId && b.OwnerId == ownerId))
            .ExecuteUpdateAsync(s => s.SetProperty(c => c.BinderId, target.Id).SetProperty(c => c.UpdatedAt, now), ct);
        if (moved != moveIds.Count) return TypedResults.NotFound();
        await db.Binders
            .Where(b => b.OwnerId == ownerId && (b.Id == target.Id || sourceBinderIds.Contains(b.Id)))
            .ExecuteUpdateAsync(s => s.SetProperty(b => b.UpdatedAt, now), ct);
        await transaction.CommitAsync(ct);
        return TypedResults.Ok(new MovedCollectionCards(moved, target.Id));
    }

    // All owned physical cards across all of the user's binders, rolled up by Oracle card for global search and bulk actions.
    private static async Task<CollectionCardsPage> ListCollectionCardsAsync(
        ClaimsPrincipal user, DeckinoDbContext db,
        string? q, Guid? binderId, string? sort, string? dir, string? currency, int? page, int? pageSize,
        CancellationToken ct)
    {
        var ownerId = OwnerId(user);
        var money = currency == "eur" ? "eur" : "usd";
        var pageNum = Math.Max(1, page ?? 1);
        var size = Math.Clamp(pageSize ?? 60, 1, 100);

        var binderNames = await db.Binders.AsNoTracking()
            .Where(b => b.OwnerId == ownerId)
            .ToDictionaryAsync(b => b.Id, b => b.Name, ct);
        if (binderNames.Count == 0 || (binderId is { } onlyBinder && !binderNames.ContainsKey(onlyBinder)))
        {
            return new CollectionCardsPage(0, 0, false, []);
        }

        var binderIds = binderId is { } selected ? new List<Guid> { selected } : binderNames.Keys.ToList();
        var search = q?.Trim();
        var pattern = string.IsNullOrEmpty(search)
            ? null
            : $"%{search.Replace("\\", "\\\\").Replace("%", "\\%").Replace("_", "\\_")}%";

        // Aggregate, filter, sort, and paginate by Oracle card in PostgreSQL so large collections (10k–100k+ cards)
        // never pull every BinderCard or Card JSONB column into memory just to return one page of 60 groups.
        var joined = db.BinderCards.AsNoTracking()
            .Where(bc => binderIds.Contains(bc.BinderId))
            .Join(db.Cards.AsNoTracking(), bc => bc.ScryfallId, c => c.Id, (bc, c) => new { bc, c });

        if (pattern is not null)
        {
            joined = joined.Where(x =>
                EF.Functions.ILike(x.c.Name, pattern, "\\") ||
                EF.Functions.ILike(x.c.SetName, pattern, "\\") ||
                EF.Functions.ILike(x.c.SetCode, pattern, "\\"));
        }

        var euros = money == "eur";
        var groupedQuery = joined
            .GroupBy(x => x.c.OracleId)
            .Select(g => new
            {
                OracleId = g.Key,
                Name = g.Min(x => x.c.Name)!,
                Count = g.Count(),
                LatestAddedAt = g.Max(x => x.bc.CreatedAt),
                TotalValue = g.Sum(x =>
                    euros
                        ? (x.bc.Finish == "nonfoil" ? x.c.Price.Eur : x.bc.Finish == "foil" ? x.c.Price.EurFoil : null) ?? 0m
                        : (x.bc.Finish == "nonfoil" ? x.c.Price.Usd : x.bc.Finish == "foil" ? x.c.Price.UsdFoil : x.c.Price.UsdEtched) ?? 0m),
            });

        var totals = await groupedQuery
            .GroupBy(_ => 1)
            .Select(g => new { TotalUnique = g.Count(), TotalCards = g.Sum(x => x.Count) })
            .FirstOrDefaultAsync(ct);

        if (totals is null || totals.TotalCards == 0)
        {
            return new CollectionCardsPage(0, 0, false, []);
        }

        var descending = dir == "desc" || (dir is null && sort is "price" or "added");
        var orderedQuery = sort switch
        {
            "price" => descending
                ? groupedQuery.OrderByDescending(g => g.TotalValue).ThenBy(g => g.Name).ThenBy(g => g.OracleId)
                : groupedQuery.OrderBy(g => g.TotalValue).ThenBy(g => g.Name).ThenBy(g => g.OracleId),
            "added" => descending
                ? groupedQuery.OrderByDescending(g => g.LatestAddedAt).ThenBy(g => g.Name).ThenBy(g => g.OracleId)
                : groupedQuery.OrderBy(g => g.LatestAddedAt).ThenBy(g => g.Name).ThenBy(g => g.OracleId),
            _ => descending
                ? groupedQuery.OrderByDescending(g => g.Name).ThenBy(g => g.OracleId)
                : groupedQuery.OrderBy(g => g.Name).ThenBy(g => g.OracleId),
        };

        var pageGroups = await orderedQuery
            .Skip((pageNum - 1) * size)
            .Take(size)
            .ToListAsync(ct);

        if (pageGroups.Count == 0)
        {
            return new CollectionCardsPage(totals.TotalCards, totals.TotalUnique, false, []);
        }

        var pageOracleIds = pageGroups.Select(g => g.OracleId).ToList();

        // Fetch physical copies and full Card details ONLY for the 60 Oracle cards on this page.
        var pageCopyQuery = db.BinderCards.AsNoTracking()
            .Where(bc => binderIds.Contains(bc.BinderId))
            .Join(db.Cards.AsNoTracking(), bc => bc.ScryfallId, c => c.Id, (bc, c) => new { bc, c })
            .Where(x => pageOracleIds.Contains(x.c.OracleId));

        if (pattern is not null)
        {
            pageCopyQuery = pageCopyQuery.Where(x =>
                EF.Functions.ILike(x.c.Name, pattern, "\\") ||
                EF.Functions.ILike(x.c.SetName, pattern, "\\") ||
                EF.Functions.ILike(x.c.SetCode, pattern, "\\"));
        }

        var pageRows = await pageCopyQuery
            .Select(x => new { x.bc, x.c.OracleId })
            .ToListAsync(ct);

        var cards = await LoadCardsAsync(db, pageRows.Select(r => r.bc.ScryfallId), ct);
        var deckCards = cards.ToDictionary(kv => kv.Key, kv => DeckCard.From(kv.Value));
        var rowsByOracle = pageRows.GroupBy(r => r.OracleId).ToDictionary(g => g.Key, g => g.Select(x => x.bc).ToList());

        var slice = pageGroups.Select(pg =>
        {
            var g = rowsByOracle[pg.OracleId];
            var copies = g
                .OrderByDescending(r => r.CreatedAt)
                .ThenBy(r => binderNames[r.BinderId], StringComparer.OrdinalIgnoreCase)
                .Select(r => new CollectionCardCopy(
                    r.Id,
                    r.BinderId,
                    binderNames[r.BinderId],
                    r.ScryfallId,
                    Codes.Parse<Finish>(r.Finish),
                    Codes.Parse<Condition>(r.Condition),
                    r.Language,
                    r.Notes,
                    r.CreatedAt,
                    r.PurchasePrice,
                    r.PurchaseCurrency is null ? null : Codes.Parse<Currency>(r.PurchaseCurrency),
                    deckCards[r.ScryfallId]))
                .ToList();
            var repId = copies[0].ScryfallId;
            var rep = cards[repId];
            var perBinder = g
                .GroupBy(r => r.BinderId)
                .Select(bg => new CollectionBinderCount(bg.Key, binderNames[bg.Key], bg.Count()))
                .OrderByDescending(b => b.Count)
                .ThenBy(b => b.BinderName, StringComparer.OrdinalIgnoreCase)
                .ToList();
            return new CollectionCardGroup(
                pg.OracleId,
                rep.Name,
                copies.Count,
                pg.TotalValue,
                copies[0].CreatedAt,
                deckCards[repId],
                perBinder,
                copies);
        }).ToList();

        var hasMore = pageNum * size < totals.TotalUnique;
        return new CollectionCardsPage(totals.TotalCards, totals.TotalUnique, hasMore, slice);
    }

    // Copies a deck's played cards into a new or existing binder as owned physical copies.
    private static async Task<Results<Ok<CopiedDeckToBinder>, NotFound, ValidationProblem>> CopyDeckToBinderAsync(
        Guid id, CopyDeckToBinderRequest request, ClaimsPrincipal user, DeckinoDbContext db, CancellationToken ct)
    {
        var ownerId = OwnerId(user);
        var deck = await db.Decks.AsNoTracking().FirstOrDefaultAsync(d => d.Id == id && d.OwnerId == ownerId, ct);
        if (deck is null) return TypedResults.NotFound();

        var condition = request.Condition;
        var language = request.Language ?? "en";
        if (!Languages.Contains(language))
        {
            return TypedResults.ValidationProblem(new Dictionary<string, string[]> { ["language"] = ["Choose a language."] });
        }

        Binder? target = null;
        var createdBinder = false;
        if (request.BinderId is { } targetId)
        {
            target = await FindAsync(db, targetId, user, ct);
            if (target is null) return TypedResults.NotFound();
        }
        else
        {
            var newName = (request.NewBinderName ?? deck.Name).Trim();
            if (newName.Length is 0 or > MaxNameLength) return NameError();
            var nowNew = DateTimeOffset.UtcNow;
            target = new Binder { OwnerId = ownerId, Name = newName, CreatedAt = nowNew, UpdatedAt = nowNew };
            createdBinder = true;
        }

        // Commander decks leave out the sideboard (maybeboard), matching deck legality and collection comparison.
        var played = deck.Cards.Commander
            .Concat(deck.Cards.Mainboard)
            .Concat(deck.Format == "commander" ? [] : deck.Cards.Sideboard)
            .ToList();
        if (played.Count == 0)
        {
            return TypedResults.ValidationProblem(new Dictionary<string, string[]> { ["cards"] = ["This deck has no cards to copy."] });
        }

        var cardsById = await LoadCardsAsync(db, played.Select(e => e.ScryfallId), ct);
        var toAdd = new List<(Guid ScryfallId, string Finish, int Copies)>();
        if (request.OnlyMissing)
        {
            var oracleIds = cardsById.Values.Select(c => c.OracleId).Distinct().ToList();
            var owned = await db.BinderCards
                .Where(bc => db.Binders.Any(b => b.Id == bc.BinderId && b.OwnerId == ownerId))
                .Join(db.Cards, bc => bc.ScryfallId, c => c.Id, (bc, c) => c.OracleId)
                .Where(o => oracleIds.Contains(o))
                .GroupBy(o => o)
                .Select(g => new { OracleId = g.Key, Count = g.Count() })
                .ToDictionaryAsync(g => g.OracleId, g => g.Count, ct);

            foreach (var group in played.Where(e => cardsById.ContainsKey(e.ScryfallId)).GroupBy(e => cardsById[e.ScryfallId].OracleId))
            {
                var budget = owned.GetValueOrDefault(group.Key);
                foreach (var entry in group)
                {
                    var covered = Math.Min(budget, entry.Quantity);
                    budget -= covered;
                    if (entry.Quantity > covered) toAdd.Add((entry.ScryfallId, entry.Finish, entry.Quantity - covered));
                }
            }
        }
        else
        {
            foreach (var entry in played.Where(e => cardsById.ContainsKey(e.ScryfallId)))
            {
                toAdd.Add((entry.ScryfallId, entry.Finish, entry.Quantity));
            }
        }

        var totalToAdd = toAdd.Sum(x => x.Copies);
        if (totalToAdd == 0)
        {
            return TypedResults.Ok(new CopiedDeckToBinder(request.BinderId ?? Guid.Empty, target.Name, false, 0, []));
        }

        var existingCount = createdBinder ? 0 : await db.BinderCards.CountAsync(c => c.BinderId == target.Id, ct);
        if (existingCount + totalToAdd > MaxCardsPerBinder)
        {
            return TypedResults.ValidationProblem(new Dictionary<string, string[]> { ["cards"] = [$"A binder holds at most {MaxCardsPerBinder} cards."] });
        }

        var now = DateTimeOffset.UtcNow;
        if (createdBinder) db.Binders.Add(target);
        else target.UpdatedAt = now;

        var addedCards = new List<BinderCard>(totalToAdd);
        foreach (var (scryfallId, finish, copies) in toAdd)
        {
            var offered = cardsById[scryfallId].Finishes;
            var resolvedFinish = offered.Contains(finish) ? finish : offered.FirstOrDefault() ?? "nonfoil";
            for (var i = 0; i < copies; i++)
            {
                var card = new BinderCard
                {
                    BinderId = target.Id,
                    ScryfallId = scryfallId,
                    Finish = resolvedFinish,
                    Condition = condition.Code(),
                    Language = language,
                    CreatedAt = now,
                    UpdatedAt = now,
                };
                db.BinderCards.Add(card);
                addedCards.Add(card);
            }
        }

        await db.SaveChangesAsync(ct);
        return TypedResults.Ok(new CopiedDeckToBinder(target.Id, target.Name, createdBinder, addedCards.Count, addedCards.Select(c => c.Id).ToList()));
    }

    // Anyone can read a public binder; a private one is a 404, the same as one that doesn't exist.
    private static async Task<Results<Ok<PublicBinder>, NotFound>> GetPublicAsync(Guid id, DeckinoDbContext db, CancellationToken ct)
    {
        var found = await db.Binders.AsNoTracking()
            .Where(b => b.Id == id && b.IsPublic)
            .Join(db.Users, b => b.OwnerId, u => u.Id, (b, u) => new { Binder = b, Owner = u.UserName!, u.AvatarCardId, u.AvatarX, u.AvatarY, u.AvatarZoom })
            .FirstOrDefaultAsync(ct);
        if (found is null) return TypedResults.NotFound();

        var rows = await db.BinderCards.AsNoTracking().Where(c => c.BinderId == id).ToListAsync(ct);
        var cards = await LoadCardsAsync(db, rows.Select(r => r.ScryfallId), ct);
        // Notes are the owner's own; the public page shows what the cards are and how many.
        var groups = rows
            .GroupBy(r => (r.ScryfallId, r.Finish, r.Condition, r.Language))
            .Select(g => new PublicBinderCard(
                g.Key.ScryfallId, Codes.Parse<Finish>(g.Key.Finish), Codes.Parse<Condition>(g.Key.Condition), g.Key.Language, g.Count(),
                DeckCard.From(cards[g.Key.ScryfallId])))
            .OrderBy(g => g.Card.Name).ThenBy(g => g.Card.SetName).ThenBy(g => g.Finish.Code()).ThenBy(g => g.Condition.Code())
            .ToList();
        var ownerAvatarUrl = await AccountEndpoints.LoadAvatarUrlAsync(found.AvatarCardId, db, ct);
        var ownerAvatarCrop = AvatarCrop.From(ownerAvatarUrl, found.AvatarX, found.AvatarY, found.AvatarZoom);
        return TypedResults.Ok(new PublicBinder(found.Binder.Id, found.Binder.Name, found.Owner, ownerAvatarUrl, ownerAvatarCrop, found.Binder.IsSelling, groups));
    }

    private static async Task<Dictionary<string, string[]>> ValidateCardAsync(BinderCardRequest? request, DeckinoDbContext db, CancellationToken ct)
    {
        var errors = new Dictionary<string, string[]>();
        if (request is null) return new() { ["card"] = ["Choose a card."] };
        if (request.Condition is null) errors["condition"] = ["Choose a condition."];
        if (!Languages.Contains(request.Language)) errors["language"] = ["Choose a language."];
        if (request.Notes?.Trim().Length > MaxNotesLength) errors["notes"] = [$"Use at most {MaxNotesLength} characters."];
        if (request.PurchasePrice is < 0 or > 999_999.99m) errors["purchasePrice"] = ["Use a price between 0 and 999,999.99."];
        var finishes = await db.Cards.Where(c => c.Id == request.ScryfallId).Select(c => c.Finishes).FirstOrDefaultAsync(ct);
        if (finishes is null) errors["scryfallId"] = ["That card doesn't exist."];
        else if (request.Finish is not { } finish || !finishes.Contains(finish.Code())) errors["finish"] = ["This printing doesn't come in that finish."];
        return errors;
    }

    private static void Apply(BinderCard card, BinderCardRequest request)
    {
        card.ScryfallId = request.ScryfallId;
        card.Condition = request.Condition!.Value.Code();
        card.Finish = request.Finish!.Value.Code();
        card.Language = request.Language!;
        card.Notes = string.IsNullOrWhiteSpace(request.Notes) ? null : request.Notes.Trim();
        if (request.PurchasePrice is { } paid)
        {
            card.PurchasePrice = Math.Round(paid, 2);
            card.PurchaseCurrency = (request.PurchaseCurrency ?? Currency.Usd).Code();
        }
        else
        {
            card.PurchasePrice = null;
            card.PurchaseCurrency = null;
        }
    }

    private static Task<Binder?> FindAsync(DeckinoDbContext db, Guid id, ClaimsPrincipal user, CancellationToken ct)
    {
        var ownerId = OwnerId(user);
        return db.Binders.FirstOrDefaultAsync(b => b.Id == id && b.OwnerId == ownerId, ct);
    }

    private static async Task<BinderDetail> DetailAsync(Binder binder, DeckinoDbContext db, CancellationToken ct)
    {
        var rows = await db.BinderCards.AsNoTracking().Where(c => c.BinderId == binder.Id).OrderBy(c => c.CreatedAt).ThenBy(c => c.Id).ToListAsync(ct);
        var cards = await LoadCardsAsync(db, rows.Select(r => r.ScryfallId), ct);
        return new BinderDetail(
            binder.Id, binder.Name, binder.IsPublic, binder.IsSelling, binder.CreatedAt, binder.UpdatedAt,
            rows.Select(r => new BinderCardDetail(
                r.Id, r.ScryfallId, Codes.Parse<Finish>(r.Finish), Codes.Parse<Condition>(r.Condition), r.Language, r.Notes,
                true, // Kept for Android <= 0.1.3 clients; drop once everyone has updated.
                r.CreatedAt,
                r.PurchasePrice,
                r.PurchaseCurrency is null ? null : Codes.Parse<Currency>(r.PurchaseCurrency),
                DeckCard.From(cards[r.ScryfallId]))).ToList());
    }

    private static Task<Dictionary<Guid, Card>> LoadCardsAsync(DeckinoDbContext db, IEnumerable<Guid> scryfallIds, CancellationToken ct)
    {
        var ids = scryfallIds.Distinct().ToList();
        return db.Cards.AsNoTracking().Where(c => ids.Contains(c.Id)).ToDictionaryAsync(c => c.Id, ct);
    }

    private static ValidationProblem NameError() =>
        TypedResults.ValidationProblem(new Dictionary<string, string[]> { ["name"] = [$"Use 1 to {MaxNameLength} characters."] });

    // RequireAuthorization guarantees the cookie's user ID claim.
    private static Guid OwnerId(ClaimsPrincipal user) => Guid.Parse(user.FindFirstValue(ClaimTypes.NameIdentifier)!);
}

// Left out (= null): a new binder's defaults, or the value an update keeps.
public record SaveBinderRequest(string? Name = null, bool? IsPublic = null, bool? IsSelling = null);
public record BinderCardRequest(
    Guid ScryfallId, Finish? Finish, Condition? Condition, string? Language, string? Notes = null,
    bool? PrintingConfirmed = null, decimal? PurchasePrice = null, Currency? PurchaseCurrency = null);
public record AddBinderCardsRequest(BinderCardRequest? Card, int Copies = 1);
public record AddManyBinderCardsRequest(List<AddBinderCardsRequest?>? Cards);
public record RemoveBinderCardsRequest(List<Guid>? CardIds);
public record AddedBinderCards(BinderDetail Binder, List<Guid> Added);
public record ImportBinderRequest(string? Name, List<AddBinderCardsRequest?>? Cards);
public record MoveBinderCardsRequest(List<Guid>? CardIds, Guid? ToBinderId);
public record MoveCollectionCardsRequest(List<Guid>? CardIds, Guid? ToBinderId);
public record MovedCollectionCards(int Moved, Guid TargetBinderId);
public record CopyDeckToBinderRequest(
    Guid? BinderId = null, string? NewBinderName = null, bool OnlyMissing = false, Condition Condition = Condition.NM, string? Language = null);
public record CopiedDeckToBinder(Guid BinderId, string BinderName, bool CreatedBinder, int Added, List<Guid> AddedCardIds);

public record CollectionCardsPage(int TotalCards, int TotalUnique, bool HasMore, List<CollectionCardGroup> Cards);
public record CollectionCardGroup(
    Guid OracleId, string Name, int Count, decimal TotalValue, DateTimeOffset LatestAddedAt, DeckCard Card,
    List<CollectionBinderCount> Binders, List<CollectionCardCopy> Copies);
public record CollectionBinderCount(Guid BinderId, string BinderName, int Count);
public record CollectionCardCopy(
    Guid Id, Guid BinderId, string BinderName, Guid ScryfallId, Finish Finish, Condition Condition, string Language, string? Notes,
    DateTimeOffset CreatedAt, decimal? PurchasePrice, Currency? PurchaseCurrency, DeckCard Card);

public record BinderSummary(Guid Id, string Name, bool IsPublic, bool IsSelling, int CardCount, string? Cover, DateTimeOffset UpdatedAt, decimal Value);

public record BinderDetail(
    Guid Id, string Name, bool IsPublic, bool IsSelling, DateTimeOffset CreatedAt, DateTimeOffset UpdatedAt, List<BinderCardDetail> Cards);

public record BinderCardDetail(
    Guid Id, Guid ScryfallId, Finish Finish, Condition Condition, string Language, string? Notes, bool PrintingConfirmed,
    DateTimeOffset CreatedAt, decimal? PurchasePrice, Currency? PurchaseCurrency, DeckCard Card);

public record PublicBinder(Guid Id, string Name, string Owner, string? OwnerAvatarUrl, AvatarCrop? OwnerAvatarCrop, bool IsSelling, List<PublicBinderCard> Cards);

public record PublicBinderCard(Guid ScryfallId, Finish Finish, Condition Condition, string Language, int Count, DeckCard Card);
