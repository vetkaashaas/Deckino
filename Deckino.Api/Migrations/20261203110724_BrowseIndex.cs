using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

namespace Deckino.Api.Migrations
{
    /// <inheritdoc />
    public partial class BrowseIndex : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropIndex(
                name: "ix_cards_default_printing",
                table: "cards");

            migrationBuilder.CreateIndex(
                name: "ix_cards_default_printing",
                table: "cards",
                column: "id",
                filter: "is_default_printing")
                .Annotation("Npgsql:IndexInclude", new[] { "oracle_id", "is_missing_upstream", "released_at", "name", "mana_value", "type_line", "colors", "layout", "rarity" });
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropIndex(
                name: "ix_cards_default_printing",
                table: "cards");

            migrationBuilder.CreateIndex(
                name: "ix_cards_default_printing",
                table: "cards",
                column: "id",
                filter: "is_default_printing");
        }
    }
}
