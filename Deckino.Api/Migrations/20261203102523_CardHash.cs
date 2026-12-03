using System;
using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

namespace Deckino.Api.Migrations
{
    /// <inheritdoc />
    public partial class CardHash : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.AddColumn<Guid>(
                name: "card_hash",
                table: "card_prices",
                type: "uuid",
                nullable: true);

            migrationBuilder.CreateIndex(
                name: "ix_cards_missing_upstream",
                table: "cards",
                column: "id",
                filter: "is_missing_upstream");
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropIndex(
                name: "ix_cards_missing_upstream",
                table: "cards");

            migrationBuilder.DropColumn(
                name: "card_hash",
                table: "card_prices");
        }
    }
}
