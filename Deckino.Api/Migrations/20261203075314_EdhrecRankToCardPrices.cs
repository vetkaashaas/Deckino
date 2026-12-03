using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

namespace Deckino.Api.Migrations
{
    /// <inheritdoc />
    public partial class EdhrecRankToCardPrices : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.AddColumn<int>(
                name: "edhrec_rank",
                table: "card_prices",
                type: "integer",
                nullable: true);

            // Moved, not dropped: name search keeps its tie-breaks until the next import.
            migrationBuilder.Sql(
                "UPDATE card_prices p SET edhrec_rank = c.edhrec_rank FROM cards c WHERE c.id = p.id AND c.edhrec_rank IS NOT NULL");

            migrationBuilder.DropColumn(
                name: "edhrec_rank",
                table: "cards");
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.AddColumn<int>(
                name: "edhrec_rank",
                table: "cards",
                type: "integer",
                nullable: true);

            migrationBuilder.Sql(
                "UPDATE cards c SET edhrec_rank = p.edhrec_rank FROM card_prices p WHERE c.id = p.id AND p.edhrec_rank IS NOT NULL");

            migrationBuilder.DropColumn(
                name: "edhrec_rank",
                table: "card_prices");
        }
    }
}
