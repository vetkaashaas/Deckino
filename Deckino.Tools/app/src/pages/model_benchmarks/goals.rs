//! UI-only summaries of saved evidence. Never infer a tray result from a Toolbox decision.
use super::hints::Metric;
use super::*;
use serde_json::Value;

fn notes<const N: usize>(items: [(Metric, String); N]) -> Div {
    h_flex()
        .flex_wrap()
        .mt(px(10.))
        .gap(px(12.))
        .children(items.into_iter().map(|(metric, text)| metric.beside(ui::muted(text))))
}

pub(super) struct Goal {
    pub(super) label: Metric,
    pub(super) detail: String,
    pub(super) value: Option<f64>,
    pub(super) sample: Option<(usize, usize)>,
    pub(super) needed: Option<usize>,
    pub(super) target: f64,
    pub(super) lower: bool,
    pub(super) count: bool,
}
fn columns() -> Div {
    h_flex()
        .flex_none()
        .gap(px(10.))
        .child(ui::dim("Measure").flex_1())
        .child(ui::muted("Result").w(px(108.)))
        .child(ui::dim("Goal").w(px(82.)))
        .child(hints::GAP.beside(ui::dim("Gap to goal")).w(px(172.)))
}
fn table(title: &str, sub: &str) -> Div {
    ui::section(Some(title), Some(sub), vec![]).child(columns())
}
impl Goal {
    fn render(&self) -> Div {
        let display = |value: Option<f64>| match value {
            None => "—".to_owned(),
            Some(v) if self.count => n0(v as usize),
            Some(v) if v > 99.9 && v < 100. => format!("{v:.4}%"),
            Some(v) => format!("{v:.2}%"),
        };
        let direction = if self.lower { -1. } else { 1. };
        let delta = self.value.map(|v| (self.target - v) * direction);
        let (gap, tone) = match delta {
            None => ("Not recorded".into(), theme::text_dim()),
            Some(d) if d <= 1e-10 => ("Met on sample".into(), theme::success()),
            Some(d) if self.count => (format!("{d:.0} over"), theme::warning()),
            Some(d) => (
                format!(
                    "{} pts {} target",
                    if d < 0.01 { "<0.01".into() } else { format!("{d:.2}") },
                    if self.lower { "above" } else { "below" }
                ),
                theme::warning(),
            ),
        };
        let target =
            format!("{} {}{}", if self.lower { "≤" } else { "≥" }, self.target, if self.count { "" } else { "%" });
        h_flex()
            .w_full()
            .gap(px(10.))
            .py(px(9.))
            .border_b_1()
            .border_color(theme::hairline())
            .child(v_flex().flex_1().min_w_0().child(self.label.heading()).child(ui::dim(self.detail.clone())))
            .child(ui::heading(display(self.value), 16.).w(px(108.)))
            .child(ui::muted(target).w(px(82.)))
            .child(v_flex().w(px(172.)).gap(px(5.)).child(ui::muted(gap).text_color(tone)).when_some(
                delta.filter(|_| !self.count && !self.lower),
                |el, d| {
                    // Error rates have a ceiling, not a progress target. Only draw
                    // bars for higher-is-better goals where the ratio is meaningful.
                    let fill = (1. - d / self.target.max(0.01)).clamp(0., 1.) as f32;
                    el.child(
                        div()
                            .w_full()
                            .h(px(4.))
                            .rounded_full()
                            .bg(theme::hairline())
                            .child(div().h_full().w(relative(fill)).rounded_full().bg(tone)),
                    )
                },
            ))
    }
}
fn rate(label: Metric, detail: &str, fraction: Option<f64>, goal: f64, lower: bool) -> Goal {
    Goal {
        label,
        detail: detail.to_owned(),
        value: fraction.filter(|f| (0.0..=1.0).contains(f)).map(|f| f * 100.),
        sample: None,
        needed: None,
        target: goal,
        lower,
        count: false,
    }
}
fn ratio(label: Metric, detail: &str, num: usize, den: usize, goal: f64, lower: bool) -> Goal {
    let target_count = goal * den as f64 / 100.;
    let shortfall = if lower {
        num.saturating_sub(target_count.floor() as usize)
    } else {
        (target_count.ceil() as usize).saturating_sub(num)
    };
    let mut desc = format!("{} of {}  ·  {detail}", n0(num), n0(den));
    if shortfall > 0 {
        desc.push_str(&format!(
            "  ·  {} {} needed on this sample",
            n0(shortfall),
            if lower { "fewer" } else { "more" }
        ));
    }
    let mut metric = rate(label, &desc, (den > 0).then(|| num as f64 / den as f64), goal, lower);
    metric.sample = Some((num, den));
    metric.needed = Some(shortfall);
    metric
}
fn errors(label: Metric, count: usize, total: usize, limit: usize) -> Goal {
    Goal {
        label,
        detail: format!("Across {} observations", n0(total)),
        value: (total > 0).then_some(count as f64),
        sample: Some((count, total)),
        needed: Some(count.saturating_sub(limit)),
        target: limit as f64,
        lower: true,
        count: true,
    }
}
pub(super) fn camera(score: &BenchmarkScore, kind: usize) -> Option<Vec<Goal>> {
    let rows = &score.rows;
    if rows.len() != score.counts.photos || rows.iter().filter(|r| r.card_present).count() != score.counts.cards {
        return None;
    }
    let cards = rows.iter().filter(|r| r.card_present);
    let n = cards.clone().count();
    let negatives = rows.len() - n;
    let found = cards.clone().filter(|r| r.extractor.found).count();
    let false_finds = rows.iter().filter(|r| !r.card_present && r.extractor.found).count();
    Some(match kind {
        EXTRACTOR => {
            vec![
                ratio(hints::FOUND, "Real cards located", found, n, 98., false),
                ratio(hints::FALSE_FINDS, "Empty frames treated as cards", false_finds, negatives, 1., true),
            ]
        }
        ARTWORK => {
            let art = cards.filter_map(|r| r.artwork.as_ref());
            let complete = art.clone().count() == n;
            let summary = &score.summary;
            let first = if complete {
                ratio(
                    hints::ART_FIRST,
                    "Hand-marked corners",
                    art.clone().filter(|a| a.correct).count(),
                    n,
                    99.5,
                    false,
                )
            } else {
                rate(hints::ART_FIRST, "Hand-marked corners", summary.artwork_top1, 99.5, false)
            };
            let top_five = if complete && art.clone().all(|a| a.in_top5.is_some()) {
                let hits = art.clone().filter(|a| a.in_top5 == Some(true)).count();
                ratio(hints::ART_TOP5, "Correct artwork in the shortlist", hits, n, 99.9, false)
            } else {
                rate(hints::ART_TOP5, "Shortlist", summary.artwork_top5, 99.9, false)
            };
            let mut values = vec![first, top_five];
            if complete && art.clone().all(|a| a.accepted.is_some()) {
                let answers = art.filter(|a| a.accepted == Some(true));
                let accepted = answers.clone().count();
                let right = answers.filter(|a| a.correct).count();
                values.extend([
                    ratio(hints::ART_PRECISION, "Correct among accepted answers", right, accepted, 99.9, false),
                    ratio(hints::ART_COVERAGE, "Photos receiving a match", accepted, n, 95., false),
                ]);
            } else {
                let coverage = summary.artwork_accepted_right.zip(summary.artwork_accepted_wrong).map(|(r, w)| r + w);
                let precision = coverage.filter(|&c| c > 0.).zip(summary.artwork_accepted_right).map(|(c, r)| r / c);
                values.extend([
                    rate(hints::ART_PRECISION, "Correct among accepted answers", precision, 99.9, false),
                    rate(hints::ART_COVERAGE, "Photos receiving a match", coverage, 95., false),
                ]);
            }
            values
        }
        _ => {
            let outcome = |s: &str| cards.clone().filter(|r| r.end_to_end.outcome == s).count();
            let rejected = rows.iter().filter(|r| !r.card_present && r.is_right()).count();
            vec![
                ratio(hints::CARD_NAME, "All card photos", outcome("right"), n, 98., false),
                errors(hints::WRONG_NAMES, outcome("wrong"), n, 0),
                ratio(hints::NO_NAME, "Missed or unanswered", outcome("none"), n, 2., true),
                ratio(hints::REJECTIONS, "Empty frames left alone", rejected, negatives, 99., false),
            ]
        }
    })
}

#[derive(Clone, Copy)]
pub(super) struct SetRates {
    total: usize,
    first: Option<usize>,
    answered: usize,
    wrong: usize,
    tray: Option<usize>,
    small: Option<(usize, usize)>,
}
impl SetRates {
    fn render(self, title: &str, sub: &str) -> Div {
        let values = self.goals();

        ui::section(Some(title), Some(sub), vec![]).child(columns()).children(values.iter().map(Goal::render)).child(
            h_flex()
                .mt(px(10.))
                .gap(px(8.))
                .flex_wrap()
                .child(
                    hints::DECLINED
                        .beside(ui::dim(format!("{} declined", n0(self.total.saturating_sub(self.answered))))),
                )
                .child(ui::dim("Aim for zero confident errors  ·  A clean sample does not prove 99% reliability")),
        )
    }
    fn goals(self) -> [Goal; 6] {
        let first = |label, description, counts| match counts {
            Some((ok, n)) => ratio(label, description, ok, n, 95., false),
            None => rate(label, description, None, 95., false),
        };
        [
            first(hints::SET_FIRST, "Includes uncertain guesses", self.first.map(|v| (v, self.total))),
            ratio(hints::SET_COVERAGE, "Confident enough to answer", self.answered, self.total, 85., false),
            ratio(
                hints::SET_PRECISION,
                "Correct among automatic answers",
                self.answered.saturating_sub(self.wrong),
                self.answered,
                99.,
                false,
            ),
            errors(hints::SET_ERRORS, self.wrong, self.answered, 1),
            first(hints::SMALL, "First choice below 180 px", self.small),
            first(
                hints::TRAY,
                if self.tray.is_some() { "Includes catalogue fallback" } else { "Only recorded in an Expo replay" },
                self.tray.map(|v| (v, self.total)),
            ),
        ]
    }
}
pub(super) fn set_rates(score: &SetBenchmarkScore) -> Option<SetRates> {
    let s = &score.summary;
    if score.rows.len() != score.counts.photos
        || s.multi_set_wrong > s.multi_set_accepted
        || s.multi_set_accepted > s.multi_set_photos
        || s.multi_set_photos > score.counts.photos
    {
        return None;
    }
    let multi = score.rows.iter().filter(|r| r.task.as_deref() == Some("multi_set"));
    let complete = multi.clone().count() == s.multi_set_photos && multi.clone().all(|r| r.set_correct.is_some());
    let small = multi.clone().filter(|r| r.card_width_px.is_some_and(|v| v < 180.));
    let rates = SetRates {
        total: s.multi_set_photos,
        answered: s.multi_set_accepted,
        wrong: s.multi_set_wrong,
        tray: None,
        first: if complete {
            Some(multi.clone().filter(|r| r.set_correct == Some(true)).count())
        } else {
            s.multi_set_top1.map(|r| (r * s.multi_set_photos as f64).round() as usize)
        },
        small: (complete && multi.clone().all(|r| r.card_width_px.is_some()))
            .then(|| (small.clone().filter(|r| r.set_correct == Some(true)).count(), small.count())),
    };
    Some(rates)
}
pub(super) fn sets(score: &SetBenchmarkScore) -> Option<Vec<Goal>> {
    let mut metrics = set_rates(score)?.goals().into_iter().collect::<Vec<_>>();
    metrics.pop(); // The final tray choice is recorded only in a replay.
    Some(metrics)
}

pub(super) enum Report {
    Finder(Value),
    Recognition(Value),
    Replay { rates: SetRates, locked: bool, version: String, exact: Option<(usize, usize, usize)> },
}
fn read(path: &std::path::Path) -> anyhow::Result<Value> {
    let f = std::fs::File::open(path).map_err(|err| anyhow::anyhow!("Cannot open {} ({err})", path.display()))?;
    anyhow::ensure!(f.metadata()?.len() < 32 * 1024 * 1024, "Report exceeds 32 MB");
    Ok(serde_json::from_reader(std::io::BufReader::new(f))?)
}
pub(super) fn load(kind: usize, path: PathBuf, version: &str) -> anyhow::Result<Report> {
    let value = read(&path)?;
    if kind != SET {
        let key = if kind == EXTRACTOR { "model_version" } else { "checkpoint_model_version" };
        anyhow::ensure!(value[key].as_str() == Some(version), "Report version does not match the selected run");
        return Ok(if kind == EXTRACTOR { Report::Finder(value) } else { Report::Recognition(value) });
    }
    let locked = value["multi"].is_object();
    let (group, small) = if locked {
        let companion = path.with_file_name("Report.md");
        anyhow::ensure!(std::fs::metadata(&companion)?.len() < 1024 * 1024, "Report.md exceeds 1 MB");
        let report = std::fs::read_to_string(companion)?;
        anyhow::ensure!(
            report.lines().take(3).any(|line| line.split_whitespace().any(|s| s == version))
                && report.lines().take(3).any(|line| line.contains("90% cutoff")),
            "Expected a matching locked Report.md next to summary.json"
        );
        (&value["multi"], &value["small"])
    } else {
        let model = value
            .as_object()
            .and_then(|models| models.values().find(|v| v["version"].as_str() == Some(version)))
            .ok_or_else(|| anyhow::anyhow!("No matching model version in the replay summary"))?;
        (&model["primary"], &model["under_180"])
    };
    let count = |group: &Value, key: &str| {
        group[key]
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .ok_or_else(|| anyhow::anyhow!("Missing count for {key}"))
    };
    let first = if locked { "first_set" } else { "top" };
    let total = count(group, "n")?;
    let answered = count(group, if locked { "auto" } else { "accepted" })?;
    let wrong = count(group, if locked { "auto_errors" } else { "wrong" })?;
    let tray = count(group, if locked { "tray_set" } else { "tray" })?;
    let right = count(group, first)?;
    let small = (count(small, first)?, count(small, "n")?);
    anyhow::ensure!(
        wrong <= answered
            && answered <= total
            && tray <= total
            && right <= total
            && small.0 <= small.1
            && small.1 <= total,
        "Inconsistent replay totals"
    );
    let exact = if locked {
        let all = &value["all"];
        let (all_count, first, tray) = (count(all, "n")?, count(all, "first_exact")?, count(all, "tray_exact")?);
        anyhow::ensure!(
            all_count >= total && first <= all_count && tray <= all_count,
            "Inconsistent exact printing counts"
        );
        Some((all_count, first, tray))
    } else {
        None
    };
    Ok(Report::Replay {
        exact,
        rates: SetRates { total, first: Some(right), answered, wrong, tray: Some(tray), small: Some(small) },
        locked,
        version: version.into(),
    })
}
pub(super) fn render(report: &Report) -> Div {
    let v = match report {
        Report::Replay { rates, locked, version, exact } => {
            let source = if *locked { "Locked · 90% cutoff" } else { "Development · recorded decisions" };
            let mut panel = (*rates).render(
                if *locked { "Expo replay  ·  Locked final" } else { "Expo replay  ·  Development" },
                &format!("{source}  ·  {version}  ·  {} multi-set photos  ·  Historical replay only", rates.total),
            );
            if let Some((total, first, tray)) = exact {
                let exact = format!(
                    "All {total} photos including same-set variants  ·  Exact printing {first}/{total} first choice  ·  {tray}/{total} in tray"
                );
                panel = panel.child(hints::EXACT.beside(ui::muted(exact)).mt(px(8.)));
            }
            return panel;
        }
        Report::Finder(v) | Report::Recognition(v) => v,
    };
    let status = match v["qualified"].as_bool() {
        Some(true) => "Qualified",
        Some(false) => "Qualification incomplete",
        None => "Qualification unknown",
    };
    let sub = format!(
        "{status}  ·  {} test examples  ·  Separate from the camera benchmark",
        v["test_samples"].as_u64().map_or_else(|| "Unknown".into(), |n| n0(n as usize))
    );
    if matches!(report, Report::Finder(_)) {
        let metrics = &v["metrics"];
        let mut panel = table("Finder evaluation  ·  Existing checks", &sub);
        for (label, key, target, lower) in [
            (hints::PRESENCE, "presence_precision", 99., false),
            (hints::RECALL, "presence_recall", 98., false),
            (hints::FALSE_FINDS, "negative_false_positive_rate", 1., true),
            (hints::MEAN, "mean_corner_error", 1.5, true),
            (hints::P95, "p95_corner_error", 4., true),
            (hints::FOUR, "all_four_within_4_percent", 95., false),
            (hints::OUTLINE, "valid_predicted_quadrilateral_rate", 99., false),
            (hints::WARP, "accepted_warp_success", 97., false),
        ] {
            panel = panel.child(rate(label, "Test split", metrics[key].as_f64(), target, lower).render())
        }
        let gate = |v: &Value| match v.as_bool() {
            Some(true) => "met",
            Some(false) => "unmet",
            None => "unknown",
        };
        let calibration = if v["calibration"]["provisional"] == true { "provisional" } else { gate(&v["calibrated"]) };
        let conditions = if v["evaluation_schema_version"].as_u64().is_some_and(|version| version >= 8) {
            "Condition tags optional".to_owned()
        } else {
            format!("Conditions {} (previous rules)", gate(&v["gates"]["conditions"]))
        };
        let qualification = notes([
            (hints::CHECKS, format!("Metric checks {}", gate(&v["gates"]["metrics"]))),
            (hints::CALIBRATION, format!("Calibration {calibration}")),
            (
                hints::TEST_COVERAGE,
                format!(
                    "Coverage {}  ·  {} with cards / {} empty",
                    gate(&v["gates"]["real_camera_coverage"]),
                    metrics["positives"],
                    metrics["negatives"]
                ),
            ),
            (hints::CONDITIONS, conditions),
        ]);
        let warnings = v["coverage_warnings"].as_array().into_iter().flatten().filter_map(Value::as_str);
        panel.child(qualification).children(warnings.map(|w| ui::dim(w.to_owned()).text_color(theme::warning())))
    } else {
        let mut panel = table("Retrieval evaluation  ·  Existing checks", &sub);
        for (label, key) in [
            (hints::ART_FIRST, "top1"),
            (hints::ART_TOP5, "top5"),
            (hints::ART_PRECISION, "accepted_precision"),
            (hints::ART_COVERAGE, "coverage"),
        ] {
            if let Some(goal) = v["targets"][key].as_f64() {
                panel = panel.child(rate(label, "Test queries", v["test"][key].as_f64(), goal * 100., false).render())
            }
        }
        if let Some((name, fraction)) = v["groups"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, g)| Some((k, g["top1"].as_f64()?)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            && let Some(goal) = v["targets"]["subgroup_top1"].as_f64()
        {
            panel = panel.child(rate(hints::WEAKEST, name, Some(fraction), goal * 100., false).render())
        }
        panel
    }
}
