using System;
using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

namespace Deckino.Api.Migrations
{
    /// <inheritdoc />
    public partial class TrainingUploadConfigs : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.CreateTable(
                name: "training_upload_configs",
                columns: table => new
                {
                    id = table.Column<int>(type: "integer", nullable: false),
                    enabled = table.Column<bool>(type: "boolean", nullable: false),
                    clear_match_score = table.Column<double>(type: "double precision", nullable: false),
                    clear_match_margin = table.Column<double>(type: "double precision", nullable: false),
                    clear_audit_rate = table.Column<double>(type: "double precision", nullable: false),
                    corner_disagreement = table.Column<double>(type: "double precision", nullable: false),
                    same_subject_interval_ms = table.Column<int>(type: "integer", nullable: false),
                    updated_at = table.Column<DateTimeOffset>(type: "timestamp with time zone", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("pk_training_upload_configs", x => x.id);
                });
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropTable(
                name: "training_upload_configs");
        }
    }
}
