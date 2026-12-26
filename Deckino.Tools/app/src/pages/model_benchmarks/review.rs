use super::*;

impl ModelBenchmarksPage {
    pub(super) fn change_scores(&self) -> Option<(Arc<BenchmarkScore>, Arc<BenchmarkScore>)> {
        let i = self.active_index()?;
        Some((self.previous(i)?.camera.clone()?, self.runs[i].camera.clone()?))
    }
    pub(super) fn changed_photos(&mut self, cx: &mut Context<Self>) -> Div {
        let Some((before, after)) = self.change_scores() else { return ui::muted("No comparable previous run.") };
        let diff = model_benchmark::compare(&before.rows, &after.rows);
        let counts = [diff.broken.len() + diff.fixed.len(), diff.broken.len(), diff.fixed.len()];
        let summary = format!(
            "{} unchanged{}",
            n0(after.rows.len() - counts[0]),
            if diff.p_value >= 0.05 { " · Inconclusive on this sample" } else { "" }
        );
        let filters = h_flex().gap(px(6.)).children(["All changes", "Regressed", "Fixed"].into_iter().enumerate().map(
            |(i, label)| {
                let title = format!("{label} · {}", n0(counts[i]));
                let id = ("change-filter", i);
                let button = if i == self.example_filter {
                    ui::primary_button(id, title, None)
                } else {
                    ui::secondary_button(id, title, None)
                };
                button.on_click(cx.listener(move |p, _, _, cx| {
                    p.example_filter = i;
                    p.offset = 0;
                    cx.notify()
                }))
            },
        ));
        let changes = match self.example_filter {
            1 => diff.broken,
            2 => diff.fixed,
            _ => diff.broken.into_iter().chain(diff.fixed).collect(),
        };
        let index = self.offset.min(changes.len().saturating_sub(1));
        let start = index / CHANGES_SHOWN * CHANGES_SHOWN;
        let mut controls = h_flex().gap(px(14.)).child(filters).child(hints::PAIRED.beside(ui::muted(summary)));
        if changes.len() > CHANGES_SHOWN {
            controls = controls
                .child(ui::secondary_button("previous-changes", "Previous", None).disabled(start == 0).on_click(
                    cx.listener(move |p, _, _, cx| {
                        p.offset = start.saturating_sub(CHANGES_SHOWN);
                        cx.notify()
                    }),
                ))
                .child(
                    ui::secondary_button("next-changes", "Next", None)
                        .disabled(start + CHANGES_SHOWN >= changes.len())
                        .on_click(cx.listener(move |p, _, _, cx| {
                            p.offset = start + CHANGES_SHOWN;
                            cx.notify()
                        })),
                );
        }
        let body = v_flex().gap(px(12.)).child(ui::heading("Changed outcomes", 22.)).child(controls);
        let Some(&(now, then)) = changes.get(index) else {
            return body.child(ui::dim("No photos in this group."));
        };
        let mut list = v_flex()
            .id(("review-changes-list", start + self.example_filter))
            .flex_1()
            .min_w_0()
            .h(px(482.))
            .gap(px(6.))
            .overflow_y_scroll();
        for (i, &(current, old)) in changes.iter().enumerate().skip(start).take(CHANGES_SHOWN) {
            let photo = self.thumbnail(&current.photo, cx);
            list = list.child(
                h_flex()
                    .id(("changed-photo", i))
                    .flex_none()
                    .gap(px(12.))
                    .p(px(8.))
                    .rounded(px(10.))
                    .cursor_pointer()
                    .bg(if i == index { theme::tint_strong() } else { theme::surface() })
                    .hover(|el| el.bg(theme::tint()))
                    .on_click(cx.listener(move |p, _, _, cx| {
                        p.offset = i;
                        cx.notify()
                    }))
                    .child(
                        div()
                            .w(px(68.))
                            .h(px(74.))
                            .rounded(px(6.))
                            .overflow_hidden()
                            .children(photo.map(|im| img(im).w(px(68.)).h(px(74.)).object_fit(ObjectFit::Contain))),
                    )
                    .child(
                        v_flex()
                            .gap(px(5.))
                            .flex_1()
                            .min_w_0()
                            .child(ui::heading(photo_name(current), 16.).truncate())
                            .child(
                                ui::muted(format!("{} → {}", old.answer(), current.answer()))
                                    .truncate()
                                    .text_color(if current.is_right() { theme::success() } else { theme::danger() }),
                            ),
                    ),
            );
        }
        let preview = self.thumbnail(&now.photo, cx);
        let outcome = |label: &str, run: &BenchmarkScore, row: &BenchmarkRow| {
            let version = if self.pipeline_group == 2 { &run.artwork_version } else { &run.extractor_version };
            let method = match row.end_to_end.method.as_deref() {
                Some("embeddings") => " · artwork",
                Some("ocr-top5" | "ocr-all") => " · OCR",
                _ if row.extractor.found && row.end_to_end.name.is_none() => " · detected a card",
                _ => "",
            };
            h_flex()
                .justify_between()
                .gap(px(14.))
                .child(ui::dim(format!("{label} · {} UTC", history::date(version, false))))
                .child(ui::muted(format!("{}{method}", row.answer())).text_right().text_color(if row.is_right() {
                    theme::success()
                } else {
                    theme::danger()
                }))
        };
        let detail = ui::section(None, None, vec![])
            .flex_1()
            .min_w_0()
            .gap(px(10.))
            .child(
                h_flex()
                    .justify_center()
                    .w_full()
                    .overflow_hidden()
                    .rounded(px(8.))
                    .bg(theme::glass())
                    .h(px(292.))
                    .children(preview.map(|im| img(im).size(px(292.)).object_fit(ObjectFit::Contain))),
            )
            .child(ui::heading(photo_name(now), 19.))
            .child(outcome("Previous", &before, then))
            .child(outcome("Selected", &after, now))
            .child(ui::dim(now.photo.clone()).truncate());
        body.child(h_flex().gap(px(16.)).items_start().child(list).child(detail))
            .child(ui::dim(format!("Previous run · {} + {}", before.extractor_version, before.artwork_version)))
            .child(session_results(&before, &after))
    }
}

fn photo_name(row: &BenchmarkRow) -> String {
    row.card_name.clone().unwrap_or_else(|| "Empty frame".into())
}

fn session_results(before: &BenchmarkScore, after: &BenchmarkScore) -> Div {
    let previous: HashSet<_> = before.rows.iter().filter(|r| r.is_right()).map(|r| &r.photo).collect();
    let mut sessions = std::collections::BTreeMap::new();
    for row in &after.rows {
        let name = if !row.card_present {
            "Empty frames"
        } else if row.session.is_empty() {
            "Benchmark folder"
        } else {
            &row.session
        };
        let (photos, old, new) = sessions.entry(name).or_insert((0usize, 0usize, 0usize));
        *photos += 1;
        *old += usize::from(previous.contains(&row.photo));
        *new += usize::from(row.is_right());
    }
    v_flex().mt(px(12.)).gap(px(6.)).child(hints::SESSIONS.heading()).children(sessions.into_iter().map(
        |(name, (photos, old, new))| {
            let rate = |n: usize| format!("{:.2}%", 100. * n as f64 / photos as f64);
            h_flex()
                .gap(px(16.))
                .child(ui::muted(name.to_owned()).flex_1().truncate())
                .child(ui::dim(format!("{} photos", n0(photos))))
                .child(ui::muted(format!("{} → {}", rate(old), rate(new))).text_right().w(px(180.)))
        },
    ))
}
