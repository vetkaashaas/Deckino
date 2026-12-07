using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

namespace Deckino.Api.Migrations
{
    /// <inheritdoc />
    public partial class BinderPurchasePrice : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.AddColumn<string>(
                name: "purchase_currency",
                table: "binder_cards",
                type: "character varying(3)",
                maxLength: 3,
                nullable: true);

            migrationBuilder.AddColumn<decimal>(
                name: "purchase_price",
                table: "binder_cards",
                type: "numeric(10,2)",
                precision: 10,
                scale: 2,
                nullable: true);

            // Backfill existing owned cards with today's market price as their starting baseline.
            migrationBuilder.Sql("""
                UPDATE binder_cards bc
                SET
                    purchase_price = CASE bc.finish
                        WHEN 'foil' THEN COALESCE(cp.usd_foil, cp.eur_foil)
                        WHEN 'etched' THEN cp.usd_etched
                        ELSE COALESCE(cp.usd, cp.eur)
                    END,
                    purchase_currency = CASE bc.finish
                        WHEN 'foil' THEN CASE WHEN cp.usd_foil IS NOT NULL THEN 'usd' WHEN cp.eur_foil IS NOT NULL THEN 'eur' END
                        WHEN 'etched' THEN CASE WHEN cp.usd_etched IS NOT NULL THEN 'usd' END
                        ELSE CASE WHEN cp.usd IS NOT NULL THEN 'usd' WHEN cp.eur IS NOT NULL THEN 'eur' END
                    END
                FROM card_prices cp
                WHERE cp.id = bc.scryfall_id
                  AND bc.purchase_price IS NULL;
                """);
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropColumn(
                name: "purchase_currency",
                table: "binder_cards");

            migrationBuilder.DropColumn(
                name: "purchase_price",
                table: "binder_cards");
        }
    }
}
