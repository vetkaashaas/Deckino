namespace Deckino.Api.Training;

// Single-row admin-editable settings (Id = 1) controlling which phone scan frames upload to the training bucket.
// Returned inside GET /api/app/config so phones pick up changes without an app store release.
public class TrainingUploadConfig
{
    public const int SingletonId = 1;

    public int Id { get; set; } = SingletonId;
    public bool Enabled { get; set; } = true;
    public double ClearMatchScore { get; set; } = 0.58;
    public double ClearMatchMargin { get; set; } = 0.15;
    public double ClearAuditRate { get; set; } = 0.01;
    public double CornerDisagreement { get; set; } = 0.02;
    public int SameSubjectIntervalMs { get; set; } = 5000;
    public DateTimeOffset UpdatedAt { get; set; }
}

public record TrainingUploadSettings(
    bool Enabled,
    double ClearMatchScore,
    double ClearMatchMargin,
    double ClearAuditRate,
    double CornerDisagreement,
    int SameSubjectIntervalMs,
    DateTimeOffset? UpdatedAt = null)
{
    public static readonly TrainingUploadSettings Default = new(
        Enabled: true,
        ClearMatchScore: 0.58,
        ClearMatchMargin: 0.15,
        ClearAuditRate: 0.01,
        CornerDisagreement: 0.02,
        SameSubjectIntervalMs: 5000);

    public static TrainingUploadSettings From(TrainingUploadConfig? row) =>
        row is null
            ? Default
            : new(
                row.Enabled,
                row.ClearMatchScore,
                row.ClearMatchMargin,
                row.ClearAuditRate,
                row.CornerDisagreement,
                row.SameSubjectIntervalMs,
                row.UpdatedAt);
}

public record SaveTrainingUploadSettingsRequest(
    bool Enabled,
    double ClearMatchScore,
    double ClearMatchMargin,
    double ClearAuditRate,
    double CornerDisagreement,
    int SameSubjectIntervalMs);
