using System;
using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

namespace Deckino.Api.Migrations
{
    /// <inheritdoc />
    public partial class AndroidBetaSignups : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.AddColumn<DateTimeOffset>(
                name: "beta_prompt_dismissed_at",
                table: "users",
                type: "timestamp with time zone",
                nullable: true);

            migrationBuilder.AddColumn<DateTimeOffset>(
                name: "last_app_sign_in_at",
                table: "users",
                type: "timestamp with time zone",
                nullable: true);

            migrationBuilder.Sql("""
                UPDATE users u
                SET last_app_sign_in_at = s.last_seen
                FROM (
                    SELECT user_id, MAX(COALESCE(rotated_at, created_at)) AS last_seen
                    FROM app_sessions
                    GROUP BY user_id
                ) s
                WHERE u.id = s.user_id;
                """);

            migrationBuilder.CreateTable(
                name: "beta_signups",
                columns: table => new
                {
                    id = table.Column<Guid>(type: "uuid", nullable: false),
                    user_id = table.Column<Guid>(type: "uuid", nullable: false),
                    google_play_email = table.Column<string>(type: "character varying(256)", maxLength: 256, nullable: false),
                    phone_model = table.Column<string>(type: "character varying(100)", maxLength: 100, nullable: true),
                    created_at = table.Column<DateTimeOffset>(type: "timestamp with time zone", nullable: false),
                    invited_at = table.Column<DateTimeOffset>(type: "timestamp with time zone", nullable: true)
                },
                constraints: table =>
                {
                    table.PrimaryKey("pk_beta_signups", x => x.id);
                    table.ForeignKey(
                        name: "fk_beta_signups_users_user_id",
                        column: x => x.user_id,
                        principalTable: "users",
                        principalColumn: "id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateIndex(
                name: "ix_beta_signups_user_id",
                table: "beta_signups",
                column: "user_id",
                unique: true);
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropTable(
                name: "beta_signups");

            migrationBuilder.DropColumn(
                name: "beta_prompt_dismissed_at",
                table: "users");

            migrationBuilder.DropColumn(
                name: "last_app_sign_in_at",
                table: "users");
        }
    }
}
