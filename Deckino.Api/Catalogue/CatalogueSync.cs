using System.IO.Compression;
using System.Security.Cryptography;
using System.Text.Json;
using Deckino.Api.Data;
using Deckino.Api.Prices;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Diagnostics.HealthChecks;
using Npgsql;
using NpgsqlTypes;

namespace Deckino.Api.Catalogue;

// Keeps the cards table in step with Scryfall's default_cards bulk file: checks on startup and every
// few hours, and imports only when Scryfall's updated_at has changed. Catalogue:BulkFile points it at a
// local .jsonl.gz instead (the E2E fixture), which goes through exactly the same import.
public sealed class CatalogueSync(
    IServiceScopeFactory scopes,
    IHttpClientFactory httpClients,
    IConfiguration configuration,
    ILogger<CatalogueSync> logger) : BackgroundService
{
    public const string HttpClientName = "scryfall";
    private static readonly TimeSpan Interval = TimeSpan.FromHours(4);
    // Body reads of a streamed download have no HttpClient timeout; a stalled connection must not hold
    // the gate and an open transaction forever. A full import normally takes about 10 seconds.
    private static readonly TimeSpan ImportDeadline = TimeSpan.FromMinutes(30);
    private readonly SemaphoreSlim _gate = new(1, 1);

    // For the health check: when a check last completed (imported or found the catalogue current).
    // In memory: every instance checks at startup.
    public DateTimeOffset StartedAt { get; } = DateTimeOffset.UtcNow;
    public DateTimeOffset? LastCheckedAt { get; private set; }
    public bool IsRunning => _gate.CurrentCount == 0;

    protected override async Task ExecuteAsync(CancellationToken stoppingToken)
    {
        using var timer = new PeriodicTimer(Interval);
        do
        {
            try
            {
                await RunAsync(force: false, stoppingToken);
            }
            catch (Exception e) when (!stoppingToken.IsCancellationRequested)
            {
                // The transaction rolled back, so the previous catalogue is intact; the next tick retries.
                logger.LogError(e, "Catalogue sync failed");
            }
        } while (await timer.WaitForNextTickAsync(stoppingToken));
    }

    // Returns the recorded run, or null when the catalogue was already up to date. Every check, scheduled or started
    // by an admin, then works the market movers out again, even a failed one: a new day moves "a week ago" on. Still
    // inside the gate, so the movers always come from the latest import. refreshMarket: false for the E2E trigger,
    // whose tests set the movers up themselves (PriceEndpoints.ForgetMarket) and run in parallel with it.
    // full: whether the import compares every printing; by default only when forced to import a file already imported.
    public async Task<CatalogueSyncRun?> RunAsync(bool force, CancellationToken ct, bool refreshMarket = true, bool? full = null)
    {
        await _gate.WaitAsync(ct);
        try
        {
            return await CheckAsync(force, full, ct);
        }
        finally
        {
            try
            {
                if (refreshMarket && !ct.IsCancellationRequested) await PriceEndpoints.RefreshMarketAsync(scopes, ct); // not while shutting down
            }
            catch (Exception e)
            {
                logger.LogError(e, "Market movers refresh failed"); // the previous movers stay
            }
            _gate.Release();
        }
    }

    private async Task<CatalogueSyncRun?> CheckAsync(bool force, bool? full, CancellationToken ct)
    {
        var (updatedAt, open) = await GetBulkFileAsync(ct);
        await using var scope = scopes.CreateAsyncScope();
        var db = scope.ServiceProvider.GetRequiredService<DeckinoDbContext>();

        var imported = await db.CatalogueSyncRuns.AnyAsync(
            r => r.BulkUpdatedAt == updatedAt && r.FinishedAt != null && r.Error == null, ct);
        if (imported && !force)
        {
            logger.LogInformation("Catalogue is up to date with bulk data from {UpdatedAt}", updatedAt);
            LastCheckedAt = DateTimeOffset.UtcNow;
            return null;
        }

        var run = new CatalogueSyncRun { StartedAt = DateTimeOffset.UtcNow, BulkUpdatedAt = updatedAt };
        db.CatalogueSyncRuns.Add(run);
        await db.SaveChangesAsync(ct);
        logger.LogInformation("Catalogue sync {RunId} started for bulk data from {UpdatedAt}", run.Id, updatedAt);
        try
        {
            using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
            deadline.CancelAfter(ImportDeadline);
            await using var stream = await open(deadline.Token);
            var icons = await GetSetIconsAsync(deadline.Token);
            var pricesChanged = await ImportAsync(db, stream, icons, run, full ?? imported, deadline.Token);
            logger.LogInformation(
                "Catalogue sync {RunId} finished: {Read} read, {Digital} digital skipped, {Inserted} inserted, {Updated} updated, {Missing} missing upstream, {Prices} prices changed",
                run.Id, run.CardsRead, run.DigitalSkipped, run.Inserted, run.Updated, run.MissingUpstream, pricesChanged);
        }
        catch (Exception e)
        {
            run.Error = e.Message;
            throw;
        }
        finally
        {
            run.FinishedAt = DateTimeOffset.UtcNow;
            await db.SaveChangesAsync(CancellationToken.None);
        }
        LastCheckedAt = DateTimeOffset.UtcNow;
        return run;
    }

    private async Task<(DateTimeOffset UpdatedAt, Func<CancellationToken, Task<Stream>> Open)> GetBulkFileAsync(
        CancellationToken ct)
    {
        if (configuration["Catalogue:BulkFile"] is { } path)
        {
            // Whole seconds, so it compares equal after a round trip through PostgreSQL's microseconds.
            var modified = DateTimeOffset.FromUnixTimeSeconds(
                new DateTimeOffset(File.GetLastWriteTimeUtc(path)).ToUnixTimeSeconds());
            return (modified, _ => Task.FromResult<Stream>(File.OpenRead(path)));
        }

        var http = httpClients.CreateClient(HttpClientName);
        var bulk = await http.GetFromJsonAsync<ScryfallBulkData>(
            "https://api.scryfall.com/bulk-data/default_cards", ScryfallCard.Json, ct)
            ?? throw new InvalidDataException("Empty bulk-data response.");
        return (bulk.UpdatedAt, async token =>
        {
            var response = await http.GetAsync(bulk.JsonlDownloadUri, HttpCompletionOption.ResponseHeadersRead, token);
            response.EnsureSuccessStatusCode();
            return await response.Content.ReadAsStreamAsync(token);
        });
    }

    // Set code -> symbol file name: Scryfall's card objects don't carry it, and plst's symbol is "planeswalker".
    // None offline (Catalogue:BulkFile): the app then falls back to the set code.
    private async Task<Dictionary<string, string>> GetSetIconsAsync(CancellationToken ct)
    {
        if (configuration["Catalogue:BulkFile"] is not null) return [];
        var http = httpClients.CreateClient(HttpClientName);
        var sets = await http.GetFromJsonAsync<ScryfallSets>("https://api.scryfall.com/sets", ScryfallCard.Json, ct)
            ?? throw new InvalidDataException("Empty sets response.");
        return sets.Data.ToDictionary(s => s.Code, s => Path.GetFileNameWithoutExtension(new Uri(s.IconSvgUri).AbsolutePath));
    }

    // Streams the gzipped JSONL into a temp table, then upserts it in one transaction:
    // a failure anywhere leaves the previous catalogue untouched. Returns how many printings' prices changed.
    // Each printing's card columns are fingerprinted (card_prices.card_hash), and only the printings whose fingerprint
    // changed carry them into the temp table and get compared with (and written to) their wide cards row: on a normal
    // day a handful, so the import reads and writes the narrow card_prices rows instead of the whole cards table.
    // full: every printing counts as changed (compared with its cards row, and regrouped), the repair for rows that no
    // longer match their fingerprint. What forcing a file that was already imported does (the admin's "Import now").
    private static async Task<int> ImportAsync(
        DeckinoDbContext db, Stream gzipped, Dictionary<string, string> icons, CatalogueSyncRun run, bool full,
        CancellationToken ct)
    {
        db.Database.SetCommandTimeout(TimeSpan.FromMinutes(10));
        await using var transaction = await db.Database.BeginTransactionAsync(ct);
        var connection = (NpgsqlConnection)db.Database.GetDbConnection();
        var cardColumns = string.Join(", ", CardColumns.Select(c => c.Name));
        var priceColumns = string.Join(", ", PriceColumns.Select(c => c.Name));
        var columns = $"{cardColumns}, {string.Join(", ", NarrowColumns.Select(c => c.Name))}, card_hash";

        var hashes = new Dictionary<Guid, Guid>();
        if (!full)
        {
            await using var stored = new NpgsqlCommand("SELECT id, card_hash FROM card_prices WHERE card_hash IS NOT NULL", connection);
            await using var result = await stored.ExecuteReaderAsync(ct);
            while (await result.ReadAsync(ct)) hashes[result.GetGuid(0)] = result.GetGuid(1);
        }

        // The cards whose default printing may have changed: those whose data changed (and any a printing moved out of),
        // those with a printing released since the last import (the default prefers released printings; imports run
        // twice a day, as Scryfall publishes), and those whose missing flag changes below.
        var since = await db.CatalogueSyncRuns
            .Where(r => r.Id != run.Id && r.FinishedAt != null && r.Error == null)
            .MaxAsync(r => (DateTimeOffset?)r.StartedAt, ct);
        var releasedAfter = since is null ? DateOnly.MinValue : DateOnly.FromDateTime(since.Value.UtcDateTime).AddDays(-1);
        var releasedBy = DateOnly.FromDateTime(DateTime.UtcNow).AddDays(1); // a day either side: PostgreSQL's CURRENT_DATE
        var regroup = new HashSet<Guid>();

        var createImportTable =
            $"CREATE TEMP TABLE card_import ON COMMIT DROP AS SELECT {columns} FROM cards JOIN card_prices USING (id) WITH NO DATA";
        await db.Database.ExecuteSqlRawAsync(createImportTable, ct);
        await using (var importer = await connection.BeginBinaryImportAsync(
                         $"COPY card_import ({columns}) FROM STDIN (FORMAT BINARY)", ct))
        {
            using var reader = new StreamReader(new GZipStream(gzipped, CompressionMode.Decompress));
            while (await reader.ReadLineAsync(ct) is { } line)
            {
                if (string.IsNullOrWhiteSpace(line)) continue;
                var card = JsonSerializer.Deserialize<ScryfallCard>(line, ScryfallCard.Json)!;
                if (card.Digital) // paper only: Arena/MTGO-only printings, Alchemy "A-" cards
                {
                    run.DigitalSkipped++;
                    continue;
                }
                run.CardsRead++;
                var row = card.ToCard();
                row.SetIcon = icons.GetValueOrDefault(row.SetCode);
                var values = CardColumns.Select(c => c.Value(row)).ToArray();
                // With the default printing rule in it: a deploy that changes the rule regroups every card once.
                object?[] fingerprinted = [DefaultPrintingOrder, .. values[1..]];
                var hash = new Guid(MD5.HashData(JsonSerializer.SerializeToUtf8Bytes(fingerprinted)));
                var isChanged = !hashes.TryGetValue(row.Id, out var storedHash) || storedHash != hash;
                if (isChanged || (row.ReleasedAt > releasedAfter && row.ReleasedAt <= releasedBy)) regroup.Add(row.OracleId);

                // An unchanged printing sends its key, prices and rank only, and no fingerprint: the rest stays null.
                await importer.StartRowAsync(ct);
                for (var i = 0; i < CardColumns.Length; i++) await WriteAsync(i == 0 || isChanged ? values[i] : null, CardColumns[i].Type);
                foreach (var (_, type, value) in NarrowColumns) await WriteAsync(value(row), type);
                await WriteAsync(isChanged ? hash : null, NpgsqlDbType.Uuid);
            }
            await importer.CompleteAsync(ct);

            async Task WriteAsync(object? value, NpgsqlDbType type)
            {
                if (value is null) await importer.WriteNullAsync(ct);
                else await importer.WriteAsync(value, type, ct);
            }
        }
        await db.Database.ExecuteSqlRawAsync("ANALYZE card_import", ct); // temp tables get no statistics otherwise
        // A changed printing may move to another Oracle ID (Scryfall merges and splits cards): the one it leaves too.
        await RegroupAsync("SELECT c.oracle_id FROM cards c JOIN card_import i USING (id) WHERE i.card_hash IS NOT NULL");

        var changed = string.Join(", ", CardColumns.Skip(1).Select(c => $"{c.Name} = excluded.{c.Name}"));
        var current = string.Join(", ", CardColumns.Skip(1).Select(c => $"cards.{c.Name}"));
        var incoming = string.Join(", ", CardColumns.Skip(1).Select(c => $"excluded.{c.Name}"));
        await using (var upsert = new NpgsqlCommand(
                         $"""
                          WITH upserted AS (
                            INSERT INTO cards ({cardColumns}, is_default_printing, is_missing_upstream)
                            SELECT {cardColumns}, false, false FROM card_import WHERE card_hash IS NOT NULL
                            ON CONFLICT (id) DO UPDATE SET {changed}
                            WHERE ({current}) IS DISTINCT FROM ({incoming})
                            RETURNING xmax = 0 AS inserted)
                          SELECT count(*) FILTER (WHERE inserted)::int, count(*) FILTER (WHERE NOT inserted)::int
                          FROM upserted
                          """, connection) { CommandTimeout = 600 })
        await using (var result = await upsert.ExecuteReaderAsync(ct))
        {
            await result.ReadAsync(ct);
            run.Inserted = result.GetInt32(0);
            run.Updated = result.GetInt32(1);
        }

        // Prices that changed (or a new printing's first ones) also become today's row in the price history, so the
        // history holds only changes: a day without a row has the price of the row before it (PriceEndpoints).
        var today = DateOnly.FromDateTime(DateTime.UtcNow);
        var setPrices = string.Join(", ", PriceColumns.Select(c => $"{c.Name} = excluded.{c.Name}"));
        var currentPrices = string.Join(", ", PriceColumns.Select(c => $"card_prices.{c.Name}"));
        var incomingPrices = string.Join(", ", PriceColumns.Select(c => $"excluded.{c.Name}"));
        int pricesChanged;
        await using (var prices = new NpgsqlCommand(
                         $"""
                          WITH changed AS (
                            INSERT INTO card_prices (id, {priceColumns})
                            SELECT id, {priceColumns} FROM card_import
                            ON CONFLICT (id) DO UPDATE SET {setPrices}
                            WHERE ({currentPrices}) IS DISTINCT FROM ({incomingPrices})
                            RETURNING id, {priceColumns}, xmax = 0 AS inserted)
                          INSERT INTO card_price_snapshots (scryfall_id, provider, date, {priceColumns})
                          SELECT id, @provider, @today, {priceColumns} FROM changed
                          WHERE NOT inserted OR COALESCE({priceColumns}) IS NOT NULL
                          ON CONFLICT (scryfall_id, provider, date) DO UPDATE SET {setPrices}
                          """, connection)
                     {
                         CommandTimeout = 600,
                         Parameters = { new("provider", PriceEndpoints.Provider), new("today", today) },
                     })
        {
            pricesChanged = await prices.ExecuteNonQueryAsync(ct);
        }

        // Not prices, so not in the history: on their own, after the upsert above has given new printings their row.
        await db.Database.ExecuteSqlRawAsync(
            """
            UPDATE card_prices p SET edhrec_rank = i.edhrec_rank, card_hash = COALESCE(i.card_hash, p.card_hash)
            FROM card_import i
            WHERE p.id = i.id AND (p.edhrec_rank, p.card_hash) IS DISTINCT FROM (i.edhrec_rank, COALESCE(i.card_hash, p.card_hash))
            """, ct);

        // Days past the history window go, except each printing's latest row from before it: the price the window
        // starts with.
        var oldest = today.AddDays(-PriceEndpoints.HistoryDays);
        await db.Database.ExecuteSqlAsync(
            $"""
             DELETE FROM card_price_snapshots s
             WHERE s.date <= {oldest} AND EXISTS (
               SELECT 1 FROM card_price_snapshots n
               WHERE n.scryfall_id = s.scryfall_id AND n.provider = s.provider AND n.date > s.date AND n.date <= {oldest})
             """, ct);

        // Printings that vanished upstream are flagged, never deleted (every printing has a card_prices row), and
        // unflagged if they come back. NOT EXISTS, not EXCEPT: the planner expects an EXCEPT to keep every printing,
        // and then reads the whole cards table.
        await RegroupAsync(
            """
            UPDATE cards SET is_missing_upstream = true FROM card_prices p
            WHERE cards.id = p.id AND NOT cards.is_missing_upstream AND NOT EXISTS (SELECT 1 FROM card_import i WHERE i.id = p.id)
            RETURNING cards.oracle_id
            """);
        await RegroupAsync(
            """
            UPDATE cards SET is_missing_upstream = false FROM card_import i
            WHERE cards.id = i.id AND cards.is_missing_upstream
            RETURNING cards.oracle_id
            """);
        run.MissingUpstream = await db.Cards.CountAsync(c => c.IsMissingUpstream, ct);

        if (regroup.Count > 0)
        {
            await using var defaults = new NpgsqlCommand(DefaultPrintingSql, connection)
            {
                CommandTimeout = 600,
                Parameters = { new("oracle_ids", regroup.ToArray()) },
            };
            await defaults.ExecuteNonQueryAsync(ct);
        }
        await transaction.CommitAsync(ct);
        return pricesChanged;

        async Task RegroupAsync(string sql)
        {
            await using var command = new NpgsqlCommand(sql, connection) { CommandTimeout = 600 };
            await using var result = await command.ExecuteReaderAsync(ct);
            while (await result.ReadAsync(ct)) regroup.Add(result.GetGuid(0));
        }
    }

    // The default printing rule, in one place: per Oracle ID, the latest released printing that is English, not
    // full art, not Secret Lair, not a promo/oversized/token/art-series/memorabilia card; otherwise the latest of any.
    // Released first, so a reprint in a set still in previews doesn't hide the card from browsing (CardEndpoints).
    // Also picks the printing a scanned artwork starts on (CardEndpoints.ByArtworkAsync).
    public const string DefaultPrintingOrder =
        """
        is_missing_upstream,
        released_at <= CURRENT_DATE DESC,
        (lang = 'en' AND NOT full_art AND set_code <> 'sld' AND NOT promo AND NOT oversized
          AND set_type NOT IN ('token', 'memorabilia')
          AND layout NOT IN ('token', 'double_faced_token', 'art_series', 'emblem')) DESC,
        released_at DESC, set_code, collector_number
        """;

    private const string DefaultPrintingSql =
        $"""
        UPDATE cards SET is_default_printing = (cards.id = d.id)
        FROM (
          SELECT DISTINCT ON (oracle_id) oracle_id, id FROM cards WHERE oracle_id = ANY(@oracle_ids)
          ORDER BY oracle_id, {DefaultPrintingOrder}
        ) d
        WHERE cards.oracle_id = d.oracle_id AND cards.is_default_printing <> (cards.id = d.id)
        """;

    // Columns the import writes to cards, in COPY order. The first must be the key.
    // JSON columns use EF's default (CLR) property names, which is how EF reads them back.
    private static readonly (string Name, NpgsqlDbType Type, Func<Card, object?> Value)[] CardColumns =
    [
        ("id", NpgsqlDbType.Uuid, c => c.Id),
        ("oracle_id", NpgsqlDbType.Uuid, c => c.OracleId),
        ("name", NpgsqlDbType.Text, c => c.Name),
        ("lang", NpgsqlDbType.Text, c => c.Lang),
        ("released_at", NpgsqlDbType.Date, c => c.ReleasedAt),
        ("layout", NpgsqlDbType.Text, c => c.Layout),
        ("mana_cost", NpgsqlDbType.Text, c => c.ManaCost),
        ("mana_value", NpgsqlDbType.Numeric, c => c.ManaValue),
        ("type_line", NpgsqlDbType.Text, c => c.TypeLine),
        ("oracle_text", NpgsqlDbType.Text, c => c.OracleText),
        ("power", NpgsqlDbType.Text, c => c.Power),
        ("toughness", NpgsqlDbType.Text, c => c.Toughness),
        ("loyalty", NpgsqlDbType.Text, c => c.Loyalty),
        ("colors", NpgsqlDbType.Array | NpgsqlDbType.Text, c => c.Colors),
        ("color_identity", NpgsqlDbType.Array | NpgsqlDbType.Text, c => c.ColorIdentity),
        ("keywords", NpgsqlDbType.Array | NpgsqlDbType.Text, c => c.Keywords),
        ("set_code", NpgsqlDbType.Text, c => c.SetCode),
        ("set_name", NpgsqlDbType.Text, c => c.SetName),
        ("set_type", NpgsqlDbType.Text, c => c.SetType),
        ("set_icon", NpgsqlDbType.Text, c => c.SetIcon),
        ("collector_number", NpgsqlDbType.Text, c => c.CollectorNumber),
        ("rarity", NpgsqlDbType.Text, c => c.Rarity),
        ("artist", NpgsqlDbType.Text, c => c.Artist),
        ("flavor_text", NpgsqlDbType.Text, c => c.FlavorText),
        ("legal_formats", NpgsqlDbType.Array | NpgsqlDbType.Text, c => c.LegalFormats),
        ("banned_formats", NpgsqlDbType.Array | NpgsqlDbType.Text, c => c.BannedFormats),
        ("restricted_formats", NpgsqlDbType.Array | NpgsqlDbType.Text, c => c.RestrictedFormats),
        ("game_changer", NpgsqlDbType.Boolean, c => c.GameChanger),
        ("images", NpgsqlDbType.Jsonb, c => c.Images is null ? null : JsonSerializer.Serialize(c.Images)),
        ("faces", NpgsqlDbType.Jsonb, c => JsonSerializer.Serialize(c.Faces)),
        ("full_art", NpgsqlDbType.Boolean, c => c.FullArt),
        ("promo", NpgsqlDbType.Boolean, c => c.Promo),
        ("digital", NpgsqlDbType.Boolean, c => c.Digital),
        ("oversized", NpgsqlDbType.Boolean, c => c.Oversized),
        ("finishes", NpgsqlDbType.Array | NpgsqlDbType.Text, c => c.Finishes),
        ("illustration_ids", NpgsqlDbType.Array | NpgsqlDbType.Uuid, c => c.IllustrationIds),
        ("token_ids", NpgsqlDbType.Array | NpgsqlDbType.Uuid, c => c.TokenIds),
    ];

    // The columns it writes to card_prices (after the key), named as card_price_snapshots names them too.
    private static readonly (string Name, NpgsqlDbType Type, Func<Card, object?> Value)[] PriceColumns =
    [
        ("usd", NpgsqlDbType.Numeric, c => c.Price.Usd),
        ("usd_foil", NpgsqlDbType.Numeric, c => c.Price.UsdFoil),
        ("usd_etched", NpgsqlDbType.Numeric, c => c.Price.UsdEtched),
        ("eur", NpgsqlDbType.Numeric, c => c.Price.Eur),
        ("eur_foil", NpgsqlDbType.Numeric, c => c.Price.EurFoil),
        ("tix", NpgsqlDbType.Numeric, c => c.Price.Tix),
    ];

    // Sent for every printing, changed or not.
    private static readonly (string Name, NpgsqlDbType Type, Func<Card, object?> Value)[] NarrowColumns =
        [.. PriceColumns, ("edhrec_rank", NpgsqlDbType.Integer, c => c.Price.EdhrecRank)];
}

// Degraded (still HTTP 200, so deploys aren't blocked) when the catalogue hasn't been checked for 12 hours (three
// missed checks). Prices and their history come with the import, so this covers them too. Startup counts as a
// check, so a new instance has 12 hours to complete its first one.
public sealed class CatalogueHealthCheck(CatalogueSync sync) : IHealthCheck
{
    private static readonly TimeSpan MaxAge = TimeSpan.FromHours(12);

    public Task<HealthCheckResult> CheckHealthAsync(HealthCheckContext context, CancellationToken cancellationToken = default)
    {
        var checkedAt = sync.LastCheckedAt ?? sync.StartedAt;
        return Task.FromResult(DateTimeOffset.UtcNow - checkedAt > MaxAge
            ? HealthCheckResult.Degraded($"No completed catalogue check since {checkedAt:u}.")
            : HealthCheckResult.Healthy());
    }
}
