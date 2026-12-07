namespace Deckino.Api.Catalogue;

// One Scryfall printing. Written only by CatalogueSync; never deleted (user data references Id).
public class Card
{
    public Guid Id { get; set; } // Scryfall ID: the exact printing
    public Guid OracleId { get; set; } // groups printings of the same card
    public required string Name { get; set; }
    public required string Lang { get; set; }
    public DateOnly ReleasedAt { get; set; }
    public required string Layout { get; set; }
    public string? ManaCost { get; set; }
    public decimal ManaValue { get; set; }
    public string? TypeLine { get; set; }
    public string? OracleText { get; set; }
    public string? Power { get; set; }
    public string? Toughness { get; set; }
    public string? Loyalty { get; set; }
    public string[] Colors { get; set; } = [];
    public string[] ColorIdentity { get; set; } = [];
    public string[] Keywords { get; set; } = [];
    public required string SetCode { get; set; }
    public required string SetName { get; set; }
    public required string SetType { get; set; }
    public string? SetIcon { get; set; } // Scryfall's set symbol file (svgs.scryfall.io/sets/<icon>.svg), often not the set code
    public required string CollectorNumber { get; set; }
    public required string Rarity { get; set; }
    public string? Artist { get; set; }
    public string? FlavorText { get; set; }
    // Scryfall legality keys; any format in none of these is not legal.
    public string[] LegalFormats { get; set; } = [];
    public string[] BannedFormats { get; set; } = [];
    public string[] RestrictedFormats { get; set; } = [];
    public bool GameChanger { get; set; }
    public CardImages? Images { get; set; } // single-image layouts; double-faced cards have per-face images
    public List<CardFace> Faces { get; set; } = []; // empty for single-faced cards
    public bool FullArt { get; set; }
    public bool Promo { get; set; }
    public bool Digital { get; set; }
    public bool Oversized { get; set; }
    public string[] Finishes { get; set; } = [];
    public CardPrice Price { get; set; } = new(); // in card_prices (DeckinoDbContext)
    // Scryfall's artwork IDs: one, or one per face for double-faced cards. What the app's scanner recognizes.
    public Guid[] IllustrationIds { get; set; } = [];
    // The tokens (and emblems) the card makes: Scryfall's all_parts with component "token". The playtest's token tray.
    public Guid[] TokenIds { get; set; } = [];
    public bool IsDefaultPrinting { get; set; } // exactly one per OracleId, see CatalogueSync.DefaultPrintingSql
    public bool IsMissingUpstream { get; set; }

    public CardImages? FrontImages => Images ?? Faces.FirstOrDefault()?.Images;
}

// A printing's prices today (their history is in card_price_snapshots), and its other daily-changing value.
public class CardPrice
{
    public int? EdhrecRank { get; set; } // how often EDHREC sees the card played (1 = most); breaks ties in name search
    public decimal? Usd { get; set; }
    public decimal? UsdFoil { get; set; }
    public decimal? UsdEtched { get; set; }
    public decimal? Eur { get; set; }
    public decimal? EurFoil { get; set; }
    public decimal? Tix { get; set; }
}

public class CardImages
{
    public required string Small { get; set; }
    public required string Normal { get; set; }
    public required string Large { get; set; }
    public string? ArtCrop { get; set; } // the illustration only; rows from before it was added fill on the next sync
}

public class CardFace
{
    public required string Name { get; set; }
    public string? ManaCost { get; set; }
    public string? TypeLine { get; set; }
    public string? OracleText { get; set; }
    public string? FlavorText { get; set; }
    public string? Power { get; set; }
    public string? Toughness { get; set; }
    public string? Loyalty { get; set; }
    public CardImages? Images { get; set; }
}

public class CatalogueSyncRun
{
    public Guid Id { get; set; }
    public DateTimeOffset StartedAt { get; set; }
    public DateTimeOffset? FinishedAt { get; set; }
    public DateTimeOffset BulkUpdatedAt { get; set; } // Scryfall's updated_at for the imported file
    public int CardsRead { get; set; }
    public int DigitalSkipped { get; set; }
    public int Inserted { get; set; }
    public int Updated { get; set; }
    public int MissingUpstream { get; set; }
    public string? Error { get; set; }
}
