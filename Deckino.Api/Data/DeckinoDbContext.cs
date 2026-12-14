using Deckino.Api.Accounts;
using Deckino.Api.Binders;
using Deckino.Api.Catalogue;
using Deckino.Api.Decks;
using Deckino.Api.Prices;
using Deckino.Api.Training;
using Deckino.Api.Wishlist;
using Microsoft.AspNetCore.DataProtection.EntityFrameworkCore;
using Microsoft.AspNetCore.Identity;
using Microsoft.AspNetCore.Identity.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore;

namespace Deckino.Api.Data;

// Npgsql generates client-side Guid keys as UUIDv7 (Guid.CreateVersion7) by default.
// IdentityUserContext: users, claims, logins and tokens, without Identity's role tables (Deckino has no roles).
public class DeckinoDbContext(DbContextOptions<DeckinoDbContext> options)
    : IdentityUserContext<User, Guid>(options), IDataProtectionKeyContext
{
    public DbSet<Card> Cards => Set<Card>();
    public DbSet<CatalogueSyncRun> CatalogueSyncRuns => Set<CatalogueSyncRun>();
    public DbSet<Deck> Decks => Set<Deck>();
    public DbSet<Binder> Binders => Set<Binder>();
    public DbSet<BinderCard> BinderCards => Set<BinderCard>();
    public DbSet<WantedCard> WantedCards => Set<WantedCard>();
    public DbSet<CardPriceSnapshot> CardPriceSnapshots => Set<CardPriceSnapshot>();
    public DbSet<AppSession> AppSessions => Set<AppSession>();
    public DbSet<TrainingUploadConfig> TrainingUploadConfigs => Set<TrainingUploadConfig>();
    public DbSet<ScannerFallbackLog> ScannerFallbackLogs => Set<ScannerFallbackLog>();

    // Encrypt login cookies and email tokens; stored here so they survive redeploys.
    public DbSet<DataProtectionKey> DataProtectionKeys => Set<DataProtectionKey>();

    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        base.OnModelCreating(modelBuilder);
        modelBuilder.HasPostgresExtension("pg_trgm");

        modelBuilder.Entity<User>(user =>
        {
            user.ToTable("users");
            user.HasOne<Card>().WithMany().HasForeignKey(u => u.AvatarCardId).OnDelete(DeleteBehavior.SetNull);
        });
        modelBuilder.Entity<IdentityUserClaim<Guid>>().ToTable("user_claims");
        modelBuilder.Entity<IdentityUserLogin<Guid>>().ToTable("user_logins");
        modelBuilder.Entity<IdentityUserToken<Guid>>().ToTable("user_tokens");
        modelBuilder.Entity<AppSession>(session =>
        {
            session.HasOne<User>().WithMany().HasForeignKey(s => s.UserId).OnDelete(DeleteBehavior.Cascade);
            session.HasIndex(s => s.UserId);
            session.HasIndex(s => s.ExpiresAt);
        });
        modelBuilder.Entity<TrainingUploadConfig>(config =>
        {
            config.Property(c => c.Id).ValueGeneratedNever();
        });
        modelBuilder.Entity<ScannerFallbackLog>(log =>
        {
            log.Property(l => l.Platform).HasMaxLength(16);
            log.Property(l => l.Manufacturer).HasMaxLength(100);
            log.Property(l => l.Brand).HasMaxLength(100);
            log.Property(l => l.Model).HasMaxLength(120);
            log.Property(l => l.OsVersion).HasMaxLength(64);
            log.Property(l => l.AppVersion).HasMaxLength(32);
            log.Property(l => l.Stage).HasMaxLength(64);
            log.Property(l => l.Reason).HasMaxLength(200);
            log.Property(l => l.ErrorMessage).HasMaxLength(4000);
            log.Property(l => l.DetailsJson).HasColumnType("jsonb");
            log.HasIndex(l => l.CreatedAt);
            log.HasIndex(l => new { l.Platform, l.Model });
            log.HasIndex(l => l.Reason);
        });

        modelBuilder.Entity<Card>(card =>
        {
            card.Property(c => c.Id).ValueGeneratedNever(); // the Scryfall ID
            card.HasIndex(c => c.OracleId);
            // A set's printings, and the set list (/api/sets) from the index alone: under 1 MB instead of every wide row.
            card.HasIndex(c => new { c.SetCode, c.SetName, c.ReleasedAt, c.SetIcon });
            card.HasIndex(c => c.Name).HasMethod("gin").HasOperators("gin_trgm_ops");
            card.HasIndex(c => c.IllustrationIds).HasMethod("gin"); // printings by scanned artwork
            // The default printings without reading the wide rows (index-only scans, while the daily import leaves most
            // rows untouched): the market movers, and browsing (CardEndpoints.SearchAsync without a name or set), which
            // reads ~6 MB here instead of ~130 MB of rows. What browsing filters and sorts on is included for that.
            card.HasIndex(c => c.Id, "DefaultPrinting").HasFilter("is_default_printing").HasDatabaseName("ix_cards_default_printing")
                .IncludeProperties(c => new
                {
                    c.OracleId, c.IsMissingUpstream, c.ReleasedAt, c.Name, c.ManaValue, c.TypeLine, c.Colors, c.Layout, c.Rarity,
                });
            // The few printings Scryfall dropped, for the import, without reading the wide rows.
            card.HasIndex(c => c.Id, "MissingUpstream").HasFilter("is_missing_upstream").HasDatabaseName("ix_cards_missing_upstream");
            // Prices and the EDHREC rank change daily and the rest of a printing rarely: a narrow table of their own,
            // so the daily import rewrites small rows instead of every wide card row. Every card has a card_prices row.
            card.OwnsOne(c => c.Price, price =>
            {
                price.ToTable("card_prices");
                price.WithOwner().HasForeignKey("Id");
                price.HasKey("Id");
                // The fingerprint of the printing's cards columns, so the import can skip the unchanged ones (CatalogueSync).
                price.Property<Guid?>("CardHash");
            });
            card.Navigation(c => c.Price).IsRequired();
            card.OwnsOne(c => c.Images, images => images.ToJson("images"));
            card.OwnsMany(c => c.Faces, faces =>
            {
                faces.ToJson("faces");
                faces.OwnsOne(f => f.Images);
            });
        });

        modelBuilder.Entity<Deck>(deck =>
        {
            deck.HasOne<User>().WithMany().HasForeignKey(d => d.OwnerId).OnDelete(DeleteBehavior.Cascade);
            deck.HasIndex(d => new { d.OwnerId, d.UpdatedAt });
            deck.HasIndex(d => d.Name).HasMethod("gin").HasOperators("gin_trgm_ops"); // public deck search
            deck.HasIndex(d => d.UpdatedAt).HasFilter("is_public"); // public decks, newest first
            deck.Property(d => d.Name).HasMaxLength(100);
            // {"commander": [{"scryfallId": …, "quantity": 1, "finish": "nonfoil"}], "mainboard": […], "sideboard": […]}
            deck.OwnsOne(d => d.Cards, cards =>
            {
                cards.ToJson("cards");
                foreach (var section in new[] { nameof(DeckCards.Commander), nameof(DeckCards.Mainboard), nameof(DeckCards.Sideboard) })
                {
                    cards.OwnsMany<DeckEntry>(section, entry =>
                    {
                        entry.HasJsonPropertyName(section.ToLowerInvariant());
                        entry.Property(e => e.ScryfallId).HasJsonPropertyName("scryfallId");
                        entry.Property(e => e.Quantity).HasJsonPropertyName("quantity");
                        entry.Property(e => e.Finish).HasJsonPropertyName("finish");
                    });
                }
            });
        });

        modelBuilder.Entity<Binder>(binder =>
        {
            binder.HasOne<User>().WithMany().HasForeignKey(b => b.OwnerId).OnDelete(DeleteBehavior.Cascade);
            binder.HasIndex(b => new { b.OwnerId, b.UpdatedAt });
            binder.Property(b => b.Name).HasMaxLength(100);
        });

        modelBuilder.Entity<BinderCard>(card =>
        {
            card.HasOne<Binder>().WithMany().HasForeignKey(c => c.BinderId).OnDelete(DeleteBehavior.Cascade);
            card.HasOne<Card>().WithMany().HasForeignKey(c => c.ScryfallId).OnDelete(DeleteBehavior.Restrict); // catalogue rows are never deleted
            card.HasIndex(c => new { c.BinderId, c.CreatedAt });
            card.Property(c => c.Condition).HasMaxLength(3);
            card.Property(c => c.Finish).HasMaxLength(7);
            card.Property(c => c.Language).HasMaxLength(3);
            card.Property(c => c.Notes).HasMaxLength(500);
            card.Property(c => c.PurchasePrice).HasPrecision(10, 2);
            card.Property(c => c.PurchaseCurrency).HasMaxLength(3);
        });

        modelBuilder.Entity<WantedCard>(wanted =>
        {
            wanted.HasOne<User>().WithMany().HasForeignKey(w => w.OwnerId).OnDelete(DeleteBehavior.Cascade);
            wanted.HasOne<Card>().WithMany().HasForeignKey(w => w.ScryfallId).OnDelete(DeleteBehavior.Restrict);
            wanted.HasIndex(w => new { w.OwnerId, w.ScryfallId }).IsUnique();
        });

        // No foreign key to cards: written in bulk, and catalogue rows are never deleted anyway.
        modelBuilder.Entity<CardPriceSnapshot>(snapshot =>
        {
            snapshot.HasKey(s => new { s.ScryfallId, s.Provider, s.Date });
            snapshot.Property(s => s.Provider).HasMaxLength(20);
            snapshot.HasIndex(s => s.Date); // the daily clean-up
        });
    }
}
