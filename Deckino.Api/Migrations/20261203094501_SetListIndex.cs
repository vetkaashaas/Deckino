using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

namespace Deckino.Api.Migrations
{
    /// <inheritdoc />
    public partial class SetListIndex : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropIndex(
                name: "ix_cards_set_code",
                table: "cards");

            migrationBuilder.CreateIndex(
                name: "ix_cards_set_code_set_name_released_at_set_icon",
                table: "cards",
                columns: new[] { "set_code", "set_name", "released_at", "set_icon" });
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropIndex(
                name: "ix_cards_set_code_set_name_released_at_set_icon",
                table: "cards");

            migrationBuilder.CreateIndex(
                name: "ix_cards_set_code",
                table: "cards",
                column: "set_code");
        }
    }
}
