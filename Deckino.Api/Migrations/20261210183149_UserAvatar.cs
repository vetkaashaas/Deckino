using System;
using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

namespace Deckino.Api.Migrations
{
    /// <inheritdoc />
    public partial class UserAvatar : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.AddColumn<Guid>(
                name: "avatar_card_id",
                table: "users",
                type: "uuid",
                nullable: true);

            migrationBuilder.CreateIndex(
                name: "ix_users_avatar_card_id",
                table: "users",
                column: "avatar_card_id");

            migrationBuilder.AddForeignKey(
                name: "fk_users_cards_avatar_card_id",
                table: "users",
                column: "avatar_card_id",
                principalTable: "cards",
                principalColumn: "id",
                onDelete: ReferentialAction.SetNull);
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropForeignKey(
                name: "fk_users_cards_avatar_card_id",
                table: "users");

            migrationBuilder.DropIndex(
                name: "ix_users_avatar_card_id",
                table: "users");

            migrationBuilder.DropColumn(
                name: "avatar_card_id",
                table: "users");
        }
    }
}
