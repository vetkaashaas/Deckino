use super::*;
use crate::pages::sync_ui::heading;
use gpui_kit::component::tooltip::Tooltip;
use history::date;

pub(super) fn score(value: f64, count: bool, precise: bool) -> String {
    if count {
        n0(value as usize)
    } else if precise {
        format!("{value:.3}%")
    } else if value > 99.9 && value < 100. {
        format!("{value:.4}%")
    } else {
        format!("{value:.2}%")
    }
}

impl ModelBenchmarksPage {
    pub(super) fn delta(&self, i: usize, k: usize) -> Div {
        let run = &self.runs[i];
        let Some((value, old)) = run.value(k).zip(self.previous(i).and_then(|p| p.value(k))) else {
            return ui::dim("N/A");
        };
        let d = value - old;
        if d.abs() < 1e-9 {
            return ui::dim("–");
        }
        let lower = run.goals.get(k).map_or(self.tab == EXTRACTOR, |g| g.lower);
        let count = run.goals.get(k).is_some_and(|g| g.count);
        let amount = if count {
            n0(d.abs() as usize)
        } else if self.tab == EXTRACTOR && k >= 2 {
            if d.abs() < 0.0005 { "<0.001 pp".into() } else { format!("{:.3} pp", d.abs()) }
        } else if d.abs() < 0.005 {
            "<0.01 pp".to_owned()
        } else {
            format!("{:.2} pp", d.abs())
        };
        ui::muted(format!("{} {amount}", if d < 0. { "↓" } else { "↑" })).text_color(if lower == (d < 0.) {
            theme::success()
        } else {
            theme::danger()
        })
    }
    pub(super) fn graph(&self, index: usize, compact: bool, cx: &mut Context<Self>) -> Div {
        let run = &self.runs[index];
        let k = self.metric;
        let metrics = self.metrics();
        let selected = if self.selected.is_some() { "Selected" } else { "Latest scored" };
        let mut stamp = format!("{selected} · {} UTC", date(run.version(self.pipeline_group), false));
        if let Some(recipe) = run.set.as_ref().and_then(|s| s.recipe.as_deref()) {
            stamp.push_str(&format!(" · {}", ui::recipe_label(recipe)));
        }
        let mode = ui::segmented(
            ["Trend", "Breakdown"]
                .into_iter()
                .enumerate()
                .map(|(i, label)| {
                    (
                        label,
                        self.breakdown == (i == 1),
                        cx.listener(move |page, _, _, cx| {
                            page.breakdown = i == 1;
                            cx.notify()
                        }),
                    )
                })
                .collect(),
        );
        let panel = ui::section(None, None, vec![])
            .flex_1()
            .min_w_0()
            .rounded(px(15.))
            .gap(px(if compact { 3. } else { 6. }))
            .py(px(if compact { 8. } else { 13. }))
            .bg(linear_gradient(
                135.,
                linear_color_stop(theme::color(0x211432), 0.),
                linear_color_stop(theme::color(0x181024), 1.),
            ));
        let height = if compact { 94. } else { 153. };
        let title = h_flex()
            .min_w_0()
            .gap(px(8.))
            .child(ui::icon(IconName::ChartLine).text_color(theme::violet()))
            .child(heading(metrics[k], 17.).truncate());
        let goal = run.goals.get(k);
        let count = goal.is_some_and(|g| g.count);
        let sample = goal.and_then(|g| g.sample).or_else(|| {
            run.set.as_ref().filter(|_| k == 5).map(|s| (s.rows.iter().filter(|r| r.correct).count(), s.rows.len()))
        });
        let caption = sample.map(|(n, total)| {
            let unit = match (self.tab, k) {
                (EXTRACTOR, 1) | (PIPELINE, 3) => "empty frames",
                (ARTWORK, 2) | (SET, 2 | 3) => "answers",
                (SET, 5) => "printing examples",
                _ => "cards",
            };
            let mut text = if count {
                format!("{} {}", n0(total), if self.tab == SET { "automatic answers" } else { "card photos" })
            } else {
                format!("{} of {} {unit}", n0(n), n0(total))
            };
            if let Some(g) = goal {
                match g.met() {
                    Some(true) => text.push_str(" · Goal met"),
                    Some(false) => text.push_str(&format!(" · {} to reach goal", g.gap())),
                    None => {}
                }
            }
            text
        });
        let headline = run
            .value(k)
            .map(|v| score(v, count, self.tab == EXTRACTOR && k >= 2))
            .unwrap_or_else(|| "Not recorded".into());
        let value = h_flex()
            .gap(px(12.))
            .child(heading(headline, if compact { 32. } else { 44. }).line_height(px(if compact { 36. } else { 49. })))
            .child(
                self.delta(index, k)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(13.))
                    .rounded(px(6.))
                    .px(px(7.))
                    .py(px(3.))
                    .bg(theme::hairline()),
            );
        let chart = if !self.breakdown {
            self.trend(index, height, count, goal.map(|g| g.target), cx)
        } else if let Some(set) = &run.set {
            set_breakdown(set, k, count)
        } else {
            self.camera_breakdown(index, k, count, height)
        };
        panel
            .child(h_flex().justify_between().gap(px(6.)).child(title).child(mode.flex_none()))
            .child(value)
            .child(
                ui::muted(caption.unwrap_or_else(|| {
                    if self.tab == EXTRACTOR && k >= 2 {
                        "Distance from marked corners as a percentage of the card diagonal".into()
                    } else {
                        "Sample counts unavailable".into()
                    }
                }))
                .text_size(px(13.))
                .truncate(),
            )
            .child(v_flex().flex_1().justify_center().min_h(px(height + 36.)).child(chart))
            .child(
                h_flex()
                    .justify_between()
                    .pt(px(5.))
                    .border_t_1()
                    .border_color(theme::hairline())
                    .gap(px(6.))
                    .child(ui::dim(stamp).text_size(px(12.)).truncate())
                    .child(match goal {
                        Some(g) => {
                            ui::dim(format!("– –  Goal {}", g.target_label())).text_color(theme::success()).flex_none()
                        }
                        None => ui::dim(if self.tab == EXTRACTOR { "Lower is better" } else { "Higher is better" }),
                    }),
            )
    }
    fn trend(&self, selected: usize, height: f32, count: bool, target: Option<f64>, cx: &mut Context<Self>) -> Div {
        let runs = self
            .runs
            .iter()
            .map(|run| TrendPoint {
                version: run.version(self.pipeline_group),
                value: run.value(self.metric),
                comparable: run.comparable,
            })
            .collect::<Vec<_>>();
        trend_chart(
            &runs,
            selected,
            TrendOptions { height, count, target, precise: self.tab == EXTRACTOR && self.metric >= 2 },
            cx,
            |p, i, cx| p.select_run(i, true, cx),
        )
    }
    fn camera_breakdown(&self, index: usize, k: usize, count: bool, height: f32) -> Div {
        let run = &self.runs[index];
        let (title, detail, bars) = self.distribution(run);
        let mut chart = v_flex().gap(px(4.));
        let goal = run.goals.get(k);
        let previous = self.previous(index).and_then(|r| r.value(k));
        let current = run.value(k);
        let max = if count { current.unwrap_or_default().max(previous.unwrap_or_default()).max(1.) } else { 100. };
        for (label, value) in [("Selected run", current), ("Previous run", previous)] {
            if let Some(v) = value {
                chart = chart.child(bar(label, score(v, count, goal.is_none()), v / max));
            }
        }
        if let Some(g) = goal {
            chart = chart.child(bar("Goal", g.target_label(), g.target / max));
        }
        chart
            .child(ui::dim(format!("{title} · {detail}")).text_size(px(12.)).truncate())
            .child(histogram(&bars, (height - 104.).max(26.)))
    }
    fn distribution(&self, r: &Run) -> (&'static str, &'static str, Vec<(&'static str, usize, usize)>) {
        let Some(s) = &r.camera else { return ("Unavailable", "No score", vec![]) };
        let cards = s.rows.iter().filter(|r| r.card_present);
        match self.tab {
            EXTRACTOR => {
                let mut bins = [0; 7];
                for row in cards {
                    let index = if !row.extractor.found {
                        6
                    } else if let Some(v) = row.extractor.corner_error {
                        [0.0025, 0.005, 0.0075, 0.01, 0.02].partition_point(|&t| v >= t)
                    } else {
                        continue;
                    };
                    bins[index] += 1
                }
                (
                    "Corner error",
                    "Cards by distance from the marked corners, as a percent of the diagonal",
                    counts(["<0.25", "0.25–0.5", "0.5–0.75", "0.75–1", "1–2", "≥2", "Missed"], bins),
                )
            }
            ARTWORK => {
                let mut bins = [0; 8];
                for v in cards.filter_map(|r| r.artwork.as_ref()?.margin) {
                    bins[[0., 0.1, 0.2, 0.3, 0.4, 0.5, 0.6].partition_point(|&t| v >= t)] += 1;
                }
                (
                    "Recognition margin",
                    "Cards by lead over the strongest wrong match",
                    counts(["<0", "0–0.1", "0.1–0.2", "0.2–0.3", "0.3–0.4", "0.4–0.5", "0.5–0.6", "≥0.6"], bins),
                )
            }
            _ => {
                let mut bins = [0; 5];
                for row in cards {
                    let i = match (row.end_to_end.outcome.as_str(), row.end_to_end.method.as_deref()) {
                        ("wrong", _) => 3,
                        ("none", _) => 2,
                        ("right", Some("embeddings")) => 0,
                        ("right", Some("ocr-top5" | "ocr-all")) => 1,
                        _ => 4,
                    };
                    bins[i] += 1
                }
                let mut bars = counts(["Artwork match", "OCR match", "No name", "Wrong name", "Other"], bins);
                if bins[4] == 0 {
                    bars.pop();
                }
                ("How cards were named", "Card photos by outcome", bars)
            }
        }
    }
}
fn bar(label: &'static str, text: String, fill: f64) -> Div {
    h_flex()
        .gap(px(10.))
        .child(ui::dim(label).w(px(105.)).flex_none())
        .child(div().flex_1().h(px(7.)).rounded_full().bg(theme::hairline()).child(
            div().h_full().rounded_full().w(relative(fill.clamp(0., 1.) as f32)).bg(linear_gradient(
                90.,
                linear_color_stop(theme::purple(), 0.),
                linear_color_stop(theme::violet(), 1.),
            )),
        ))
        .child(
            div().w(px(135.)).flex_none().text_right().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(text),
        )
}

fn set_breakdown(set: &SetBenchmarkScore, metric: usize, count: bool) -> Div {
    let mut groups = [("1 printing", 0, 0), ("2 printings", 0, 0), ("3–4 printings", 0, 0), ("5+ printings", 0, 0)];
    for row in &set.rows {
        let group = match row.candidates {
            Some(1) => 0,
            Some(2) => 1,
            Some(3 | 4) => 2,
            Some(5..) => 3,
            _ => continue,
        };
        if metric != 5 && row.task.as_deref() != Some("multi_set") {
            continue;
        }
        let accepted = row.confidence.is_some_and(|v| v >= 0.9);
        let hit = match metric {
            0 => row.set_correct,
            1 => Some(accepted),
            2 if accepted => row.set_correct,
            3 if accepted => row.set_correct.map(|right| !right),
            4 if row.card_width_px.is_some_and(|w| w < 180.) => row.set_correct,
            5 => Some(row.correct),
            _ => continue,
        };
        if let Some(hit) = hit {
            groups[group].2 += 1;
            groups[group].1 += usize::from(hit);
        }
    }
    let max = groups.iter().map(|g| g.1).max().unwrap_or_default().max(1);
    v_flex().gap(px(16.)).children(groups.into_iter().skip(usize::from(groups[0].2 == 0)).map(|(label, n, total)| {
        if total == 0 {
            return bar(label, "N/A".into(), 0.);
        }
        let ratio = n as f64 / total as f64;
        if count {
            bar(label, format!("{n} of {total}"), n as f64 / max as f64)
        } else {
            bar(label, format!("{n} / {total}   {}", score(100. * ratio, false, false)), ratio)
        }
    }))
}

fn counts<const N: usize>(labels: [&'static str; N], values: [usize; N]) -> Vec<(&'static str, usize, usize)> {
    labels.into_iter().zip(values).map(|(label, n)| (label, n, 0)).collect()
}
fn histogram(bars: &[(&str, usize, usize)], height: f32) -> Div {
    let max = bars.iter().map(|b| b.1).max().unwrap_or(0);
    if max == 0 && bars.iter().all(|b| b.2 == 0) {
        return ui::dim("No breakdown recorded for this run.").py(px(24.));
    }
    h_flex().items_end().h(px(height + 36.)).children(bars.iter().map(|&(label, n, total)| {
        let h = height * n as f32 / if total > 0 { total } else { max.max(1) } as f32;
        v_flex()
            .flex_1()
            .items_center()
            .gap(px(4.))
            .child(ui::muted(if total > 0 { format!("{n} / {total}") } else { n0(n) }))
            .child(div().rounded_t(px(5.)).w(relative(0.65)).max_w(px(88.)).h(px(h.max(1.))).bg(linear_gradient(
                180.,
                linear_color_stop(theme::violet(), 0.),
                linear_color_stop(theme::purple(), 1.),
            )))
            .child(ui::dim(label.to_owned()).text_size(px(12.)))
    }))
}
fn line(window: &mut Window, points: &[Point<Pixels>], width: f32, color: Hsla, dash: bool) {
    let mut p = PathBuilder::stroke(px(width));
    if dash {
        p = p.dash_array(&[px(6.), px(5.)])
    }
    p.add_polygon(points, false);
    if let Ok(path) = p.build() {
        window.paint_path(path, color);
    }
}

pub(in crate::pages) struct TrendPoint<'a> {
    pub version: &'a str,
    pub value: Option<f64>,
    pub comparable: bool,
}

#[derive(Default)]
pub(in crate::pages) struct TrendOptions {
    pub height: f32,
    pub target: Option<f64>,
    pub count: bool,
    pub precise: bool,
}

pub(in crate::pages) fn trend_chart<T: 'static>(
    runs: &[TrendPoint<'_>],
    selected: usize,
    options: TrendOptions,
    cx: &mut Context<T>,
    select: impl Fn(&mut T, usize, &mut Context<T>) + Copy + 'static,
) -> Div {
    let TrendOptions { height, count, target, precise } = options;
    let values = runs.iter().map(|r| r.value).collect::<Vec<_>>();
    if values.iter().all(Option::is_none) {
        return ui::dim("No results recorded for this metric.").py(px(24.));
    }
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for v in values.iter().flatten().copied().chain(target) {
        lo = lo.min(v);
        hi = hi.max(v)
    }
    let step = [0.05, 0.1, 0.25, 0.5, 1., 2., 2.5, 5., 10., 15., 20., 25., 50., 100.]
        .into_iter()
        .find(|s| *s >= (hi - lo) / 4. && (!count || *s >= 1.))
        .unwrap_or(((hi - lo) / 4.).ceil().max(1.));
    lo = ((lo / step - 0.05).floor() * step).max(0.);
    hi = ((hi / step + 0.05).ceil() * step).max(lo + 2. * step);
    if !count {
        hi = hi.min(100.);
        lo = lo.min(hi - 2. * step).max(0.)
    }
    let y = |v: f64| ((hi - v) / (hi - lo)) as f32;
    let n = values.len();
    let x = |i: usize| if n == 1 { 0.5 } else { i as f32 / (n - 1) as f32 };
    let mut points = Vec::with_capacity(n);
    for (i, value) in values.iter().enumerate() {
        if i > 0 && !runs[i].comparable {
            points.push(None);
        }
        points.push(value.map(|v| (x(i), y(v))));
    }
    let ticks = ((hi - lo) / step).round() as usize;
    let goal_y = target.map(y);
    let plot = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let at = |x: f32, y: f32| {
                point(bounds.origin.x + bounds.size.width * x, bounds.origin.y + bounds.size.height * y)
            };
            for i in 0..=ticks {
                let yy = i as f32 / ticks as f32;
                line(window, &[at(0., yy), at(1., yy)], 1., theme::hairline(), false);
            }
            if let Some(yy) = goal_y {
                line(window, &[at(0., yy), at(1., yy)], 1.4, theme::success().opacity(0.82), true)
            }
            // Leave gaps at missing runs and between different benchmark samples.
            for chunk in points.split(Option::is_none) {
                if chunk.len() < 2 {
                    continue;
                }
                let mut path: Vec<_> = chunk.iter().flatten().map(|&(x, y)| at(x, y)).collect();
                let bottom = at(0., 1.).y;
                path.push(point(path.last().unwrap().x, bottom));
                path.push(point(path[0].x, bottom));
                let mut area = PathBuilder::fill();
                area.add_polygon(&path, true);
                if let Ok(p) = area.build() {
                    window.paint_path(
                        p,
                        linear_gradient(
                            180.,
                            linear_color_stop(theme::violet().opacity(0.31), 0.),
                            linear_color_stop(theme::purple().opacity(0.025), 1.),
                        ),
                    )
                }
                line(window, &path[..path.len() - 2], 2.5, theme::violet(), false);
            }
        },
    )
    .absolute()
    .size_full();
    let mut grid =
        div().relative().h(px(height)).flex_none().ml(px(58.)).mr(px(28.)).mt(px(12.)).mb(px(24.)).child(plot);
    for i in 0..=ticks {
        let v = lo + step * i as f64;
        let label = format!("{:.2}", v);
        let label = label.trim_end_matches('0').trim_end_matches('.');
        grid = grid.child(
            ui::dim(format!("{label}{}", if count { "" } else { "%" }))
                .absolute()
                .text_size(px(11.))
                .text_right()
                .top(relative(y(v)))
                .mt(px(-8.))
                .left(px(-60.))
                .w(px(50.)),
        );
    }
    let marks = n.min(if height <= 100. { 4 } else { 6 });
    let mut last_date = String::new();
    for j in 0..marks {
        let i = if marks == 1 { 0 } else { (j * (n - 1) + (marks - 1) / 2) / (marks - 1) };
        let day = date(runs[i].version, true);
        let stamp = date(runs[i].version, false);
        let label = if day == last_date { stamp.rsplit(" · ").next().unwrap_or(&day) } else { &day };
        grid = grid.child(
            ui::dim(label.to_owned())
                .absolute()
                .text_size(px(11.))
                .truncate()
                .top(px(height + 6.))
                .left(relative(x(i)))
                .ml(px(-31.))
                .w(px(62.))
                .text_center(),
        );
        last_date = day;
    }
    for (i, value) in values.iter().enumerate() {
        let Some(v) = *value else { continue };
        let tip = format!("{} UTC · {}", date(runs[i].version, false), score(v, count, precise));
        let focus = i == selected;
        grid = grid.child(
            div()
                .id(("point", i))
                .absolute()
                .left(relative(x(i)))
                .top(relative(y(v)))
                .ml(px(-11.))
                .mt(px(-11.))
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .when(focus, |el| el.bg(theme::violet().opacity(0.24)))
                .hover(|s| s.bg(theme::violet().opacity(0.32)))
                .cursor_pointer()
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .on_click(cx.listener(move |p, _, _, cx| select(p, i, cx)))
                .child(
                    div()
                        .size(px(if focus { 12. } else { 9. }))
                        .rounded_full()
                        .border_2()
                        .border_color(theme::violet())
                        .bg(if focus { theme::text() } else { theme::surface() }),
                ),
        );
    }
    grid
}
