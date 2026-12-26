use super::*;
use history::date;

impl ModelBenchmarksPage {
    pub(super) fn dashboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        mut actions: Vec<AnyElement>,
        loading: bool,
    ) -> Stateful<Div> {
        let compact = window.viewport_size().height < px(850.);
        let pipeline = self.tab == PIPELINE;
        let id = self.active().map(|r| r.key.id().to_owned());
        let report =
            id.as_ref().map(|v| (self.tab, v.clone())).filter(|key| !pipeline && self.reports.contains_key(key));
        let inspecting = self.examples || self.changes;
        if !self.guide {
            if inspecting || report.is_some() {
                let key = report.clone();
                actions.insert(
                    0,
                    ui::secondary_button("back-to-scores", "Back to scores", Some(IconName::ArrowLeft))
                        .on_click(cx.listener(move |p, _, _, cx| {
                            p.examples = false;
                            p.changes = false;
                            if let Some(k) = &key {
                                p.reports.remove(k);
                            }
                            cx.notify()
                        }))
                        .into_any_element(),
                );
            } else {
                if !pipeline && id.is_some() {
                    actions.insert(
                        0,
                        ui::secondary_button(
                            "load-report",
                            if self.reading_report {
                                "Loading…"
                            } else if self.tab == SET {
                                "Open Expo replay"
                            } else {
                                "Training evaluation"
                            },
                            Some(IconName::FolderOpen),
                        )
                        .disabled(self.reading_report)
                        .on_click(cx.listener(|p, _, _, cx| p.load_report(cx)))
                        .into_any_element(),
                    );
                }
                if self.active().is_some_and(|r| r.camera.is_some() || r.set.is_some()) {
                    actions.insert(
                        0,
                        ui::secondary_button("inspect", "Inspect results", Some(IconName::Search))
                            .on_click(cx.listener(|p, _, _, cx| {
                                p.examples = true;
                                p.example_filter = 0;
                                p.offset = 0;
                                cx.notify()
                            }))
                            .into_any_element(),
                    );
                }
            }
        }
        let tabs = h_flex().flex_none().gap(px(24.)).border_b_1().border_color(theme::hairline()).children(
            [
                ("Scan pipeline", PIPELINE, IconName::Workflow),
                ("Card finder", EXTRACTOR, IconName::Scan),
                ("Card recognizer", ARTWORK, IconName::Search),
                ("Set identifier", SET, IconName::Layers),
            ]
            .into_iter()
            .map(|(label, kind, icon)| {
                let active = self.tab == kind;
                h_flex()
                    .id(("bench-tab", kind))
                    .gap(px(7.))
                    .cursor_pointer()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .pb(px(9.))
                    .border_b_2()
                    .border_color(if active { theme::violet() } else { transparent_black() })
                    .text_color(if active { theme::text() } else { theme::text_dim() })
                    .hover(|el| el.text_color(theme::violet()))
                    .child(ui::icon(icon))
                    .child(label)
                    .on_click(cx.listener(move |p, _, _, cx| {
                        p.open_tab(kind);
                        cx.notify()
                    }))
            }),
        );
        let mut page = ui::page(("benchmarks", self.tab), false)
            .gap(px(if compact { 8. } else { 12. }))
            .pt(px(if compact { 9. } else { 16. }))
            .child(ui::page_header(DISPLAY_NAME, "", None, actions))
            .child(tabs);
        if self.guide {
            return page.child(self.metric_guide());
        }
        if self.busy || self.nothing_to_score() || self.status != self.scoring_status() {
            page = page
                .child(
                    ui::muted(if loading {
                        "Reading local models and saved scores…".into()
                    } else {
                        self.status.clone()
                    })
                    .truncate(),
                )
                .children(self.progress.map(|(done, total)| {
                    Progress::new("benchmark-progress").value(done as f32 * 100. / total.max(1) as f32)
                }));
        }
        page = page.children(self.jump_warning.clone().map(|s| ui::muted(s).text_color(theme::warning())));
        if loading && self.runs.is_empty() {
            return page;
        }
        if inspecting || report.is_some() {
            let mut body =
                v_flex().flex_1().min_h_0().gap(px(10.)).id(("benchmark-details", self.tab)).overflow_y_scroll();
            if let Some(r) = self.active() {
                body = body.child(ui::version_line("copy-run", r.key.full(), r.key.full(), false))
            }
            let detail = if let Some(saved) = report.and_then(|k| self.reports.get(&k)) {
                match saved {
                    Ok(data) => goals::render(data),
                    Err(err) => ui::muted(format!("Report unavailable · {err}")).text_color(theme::warning()),
                }
            } else if self.changes {
                self.changed_photos(cx)
            } else {
                self.inspect_rows(cx)
            };
            return page.child(body.child(detail));
        }
        if pipeline {
            let modes = ui::segmented(
                ["Both models", "Finder only", "Recognizer only"]
                    .into_iter()
                    .enumerate()
                    .map(|(i, label)| {
                        (
                            label,
                            self.pipeline_group == i,
                            cx.listener(move |p, _, _, cx| {
                                p.open_tab(PIPELINE);
                                p.pipeline_group = i;
                                p.rebuild();
                                cx.notify()
                            }),
                        )
                    })
                    .collect(),
            );
            let mut history = h_flex().gap(px(12.)).flex_none().child(ui::dim("History")).child(modes);
            let fixed = match self.pipeline_group {
                1 => self.artworks.last().map(|v| format!("Recognizer fixed at {}", date(v, false))),
                2 => self.extractors.last().map(|v| format!("Finder fixed at {}", date(v, false))),
                _ => None,
            };
            history = history.children(fixed.map(ui::dim));
            if let Some((a, b)) = self.change_scores() {
                let changes = model_benchmark::compare(&a.rows, &b.rows);
                let n = changes.fixed.len() + changes.broken.len();
                if n > 0 {
                    history = history.child(
                        ui::secondary_button("review-changes", format!("Review {n} changes"), Some(IconName::Images))
                            .on_click(cx.listener(|p, _, _, cx| {
                                p.changes = true;
                                p.example_filter = 0;
                                p.offset = 0;
                                cx.notify()
                            })),
                    );
                }
            }
            page = page.child(history);
        }
        if self.runs.is_empty() {
            return page.child(ui::muted(if pipeline {
                "Pipeline scores need both a finder and recognizer. Open each model tab to prepare missing phone files."
            } else {
                "No local models. Pull a run from Model Sync."
            }));
        }
        let active = self.active_index().unwrap_or(0);
        let run = &self.runs[active];
        if !run.goals.is_empty() {
            page = page.child(self.graph(active, compact, cx));
        } else {
            page = page.child(
                ui::muted(if run.missing_files.is_some() {
                    "Prepare the missing phone files to score this run."
                } else if run.camera.is_some() || run.set.is_some() {
                    "This saved score is incomplete. Refresh the benchmark."
                } else {
                    "No score yet for this run on the current photos."
                })
                .text_color(theme::warning()),
            );
        }
        let gaps = ui::segmented(
            ["Scores", "Needed to meet goal"]
                .into_iter()
                .enumerate()
                .map(|(i, label)| {
                    (
                        label,
                        self.needed == (i == 1),
                        cx.listener(move |p, _, _, cx| {
                            p.needed = i == 1;
                            cx.notify()
                        }),
                    )
                })
                .collect(),
        );
        let sample = if let Some(s) = &run.camera {
            if self.tab == ARTWORK {
                format!("{} cards with hand-marked corners", n0(s.counts.cards))
            } else {
                format!("{} cards, {} empty frames", n0(s.counts.cards), n0(s.counts.no_card))
            }
        } else if let Some(s) = &run.set {
            format!(
                "{} multi-set photos · {} under 180 px",
                n0(s.summary.multi_set_photos),
                n0(s.rows
                    .iter()
                    .filter(|r| r.task.as_deref() == Some("multi_set") && r.card_width_px.is_some_and(|w| w < 180.))
                    .count())
            )
        } else {
            "No sample".into()
        };
        let missing = self.runs.iter().filter(|r| r.goals.is_empty()).count();
        let summary = format!(
            "{} {} · {sample}{}",
            self.runs.len(),
            if pipeline { "pairs" } else { "trained models" },
            if missing > 0 { format!(" · {missing} unscored") } else { String::new() }
        );
        page.child(
            h_flex()
                .justify_between()
                .flex_none()
                .child(
                    h_flex()
                        .gap(px(14.))
                        .child(ui::heading(if pipeline { "Goals by pipeline" } else { "Goals by model" }, 21.))
                        .child(ui::dim(summary)),
                )
                .child(gaps),
        )
        .child(self.table(window, cx))
        .child(
            h_flex()
                .flex_none()
                .gap(px(14.))
                .child(legend(theme::success(), "Goal met"))
                .child(legend(theme::warning(), "Goal missed"))
                .child(
                    ui::dim(if self.needed {
                        "Counts use the same sample size."
                    } else {
                        "Change vs previous run · pp = percentage points · N/A = no comparable result"
                    })
                    .flex_1()
                    .truncate(),
                )
                .child(ui::dim("Select a run for details")),
        )
    }
    fn table(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let labels = self.labels();
        let template = self.runs.iter().find(|r| !r.goals.is_empty());
        let wide = window.viewport_size().width >= px(if self.tab == SET { 1530. } else { 1300. });
        let size = labels.len();
        let mut header = h_flex().flex_none().bg(theme::color(0x2B193D)).px(px(12.)).py(px(8.)).gap(px(7.));
        for col in 0..=size + 1 {
            let (name, hint) = if col == 0 {
                (if self.tab == PIPELINE { "Finder + recognizer" } else { "Model run" }, "UTC".to_string())
            } else if col == size + 1 {
                ("Met", format!("of {size}"))
            } else {
                (labels[col - 1], template.map(|r| r.goals[col - 1].target_label()).unwrap_or_default())
            };
            let sorted = self.sort.unwrap_or(0) == col;
            let title = format!("{name}{}", if sorted { if self.ascending { " ↑" } else { " ↓" } } else { "" });
            let current = !self.breakdown && col > 0 && col <= size && col - 1 == self.metric;
            header = header.child(
                column(col, size)
                    .id(("sort-benchmark", col))
                    .cursor_pointer()
                    .gap(px(2.))
                    .text_color(if current { theme::violet() } else { theme::text() })
                    .hover(|el| el.text_color(theme::lavender()))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(ui::dim(hint).text_size(px(12.)).text_color(theme::lavender()))
                    .on_click(cx.listener(move |p, _, _, cx| {
                        p.ascending = if sorted {
                            !p.ascending
                        } else if col > 0 && col <= size {
                            p.runs.iter().find_map(|r| r.goals.get(col - 1)).is_some_and(|g| g.lower)
                        } else {
                            false
                        };
                        p.sort = Some(col);
                        p.scroll.scroll_to_top_of_item(0);
                        cx.notify()
                    })),
            );
        }
        let active = self.active_index();
        let rows = self
            .ordered()
            .into_iter()
            .map(|i| {
                let r = &self.runs[i];
                let expanded = self.selected.as_ref() == Some(&r.key);
                let (title, sub) = match &r.key {
                    RunKey::Pipeline(f, a) => {
                        (format!("F · {}", date(f, false)), Some(format!("R · {}", date(a, false))))
                    }
                    RunKey::Single(id) => {
                        if let Some(recipe) = r.set.as_ref().and_then(|s| s.recipe.as_deref()) {
                            (ui::recipe_label(recipe).to_owned(), Some(date(id, false)))
                        } else {
                            (date(id, false), None)
                        }
                    }
                };
                let mut row = h_flex()
                    .id(("bench-row", i))
                    .px(px(12.))
                    .py(px(9.))
                    .gap(px(7.))
                    .cursor_pointer()
                    .when(active == Some(i), |el| el.bg(theme::tint()))
                    .hover(|el| el.bg(theme::tint_strong()))
                    .on_click(cx.listener(move |p, _, _, cx| p.select_run(i, false, cx)))
                    .child(
                        h_flex()
                            .flex_none()
                            .w(px(175.))
                            .gap(px(6.))
                            .child(ui::icon(if expanded { IconName::ChevronDown } else { IconName::ChevronRight }))
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_size(px(13.))
                                            .truncate()
                                            .child(title),
                                    )
                                    .children(sub.map(|s| ui::dim(s).text_size(px(12.)).truncate())),
                            ),
                    );
                if r.goals.is_empty() {
                    let state = if r.missing_files.is_some() {
                        "Missing phone files"
                    } else if r.camera.is_some() || r.set.is_some() {
                        "Incomplete score"
                    } else {
                        "Unscored"
                    };
                    row = row.child(ui::dim(state).flex_1().text_right());
                } else {
                    for (k, g) in r.goals.iter().enumerate() {
                        let color = match g.met() {
                            Some(true) => theme::success(),
                            Some(false) => theme::warning(),
                            None => theme::text_dim(),
                        };
                        let text = if self.needed {
                            g.gap()
                        } else {
                            g.value.map(|v| graph::score(v, g.count, false)).unwrap_or_else(|| "N/A".into())
                        };
                        let score = h_flex()
                            .gap(px(6.))
                            .child(div().rounded_full().size(px(7.)).bg(color))
                            .child(div().font_weight(FontWeight::SEMIBOLD).text_size(px(14.)).child(text));
                        row = row.child(
                            column(k + 1, size)
                                .when(wide, |el| el.flex_row().items_center().justify_end())
                                .child(score)
                                .when(!self.needed, |el| {
                                    el.child(
                                        self.delta(i, k).text_size(px(12.)).text_right().when(wide, |el| el.w(px(83.))),
                                    )
                                }),
                        );
                    }
                    row = row.child(
                        column(size + 1, size).gap(px(4.)).child(ui::muted(format!("{} / {size}", r.met()))).child(
                            h_flex().gap(px(3.)).children(r.goals.iter().map(|g| {
                                div().w(px(8.)).h(px(4.)).rounded_full().bg(if g.met() == Some(true) {
                                    theme::success()
                                } else {
                                    theme::hairline()
                                })
                            })),
                        ),
                    );
                }
                v_flex()
                    .flex_none()
                    .border_b_1()
                    .border_color(theme::hairline())
                    .child(row)
                    .when(expanded, |el| el.child(self.details(i, cx)))
            })
            .collect::<Vec<_>>();
        v_flex()
            .flex_1()
            .min_h_0()
            .rounded(px(12.))
            .overflow_hidden()
            .bg(theme::surface())
            .border_1()
            .border_color(theme::hairline())
            .child(header)
            .child(
                v_flex()
                    .id(("goals-list", self.tab))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows),
            )
    }
    fn run_notes(&self, run: &Run) -> Div {
        let notes = h_flex().flex_wrap().gap(px(14.));
        if let Some(s) = &run.set {
            let scale = s.confidence_scale.map_or_else(|| "N/A".into(), |v| format!("{v:.1}"));
            let accepted = s.summary.multi_set_accepted;
            let declined = s.summary.multi_set_photos.saturating_sub(accepted);
            return notes
                .child(hints::ANSWERED.beside(ui::dim(format!("{} answered", n0(accepted)))))
                .child(hints::DECLINED.beside(ui::dim(format!("{} declined", n0(declined)))))
                .child(hints::SCALE.beside(ui::dim(format!("Confidence scale · {scale}"))))
                .child(
                    hints::SET_MARGIN
                        .beside(ui::dim(format!("Mean printing margin · {}", margin(s.summary.margin_mean)))),
                );
        }
        let Some(score) = &run.camera else { return notes };
        match self.tab {
            EXTRACTOR => {
                let error = |i| run.value(i).map_or_else(|| "N/A".into(), |v| graph::score(v, false, true));
                notes
                    .child(hints::MEDIAN.beside(ui::dim(format!("Median corner error · {}", error(2)))))
                    .child(hints::CAPPED.beside(ui::dim(format!("Capped mean · {}", error(3)))))
            }
            ARTWORK => {
                notes.child(hints::ART_MARGIN.beside(ui::dim(format!(
                    "Mean recognition margin · {}",
                    margin(score.summary.artwork_margin_mean)
                ))))
            }
            _ => {
                let rows = &score.rows;
                let right = rows.iter().filter(|r| r.is_right()).count();
                let wrong = rows.iter().filter(|r| r.end_to_end.outcome == "wrong").count();
                let missed = rows.iter().filter(|r| r.card_present && !r.extractor.found).count();
                let unnamed = rows
                    .iter()
                    .filter(|r| r.card_present && r.extractor.found && r.end_to_end.outcome == "none")
                    .count();
                notes
                    .child(hints::OVERALL.beside(ui::dim(format!(
                        "{} / {} correct overall",
                        n0(right),
                        n0(rows.len())
                    ))))
                    .child(hints::WRONG_OVERALL.beside(ui::dim(format!("{} wrong overall", n0(wrong)))))
                    .child(hints::MISSED.beside(ui::dim(format!("{} missed", n0(missed)))))
                    .child(hints::UNNAMED.beside(ui::dim(format!("{} found without a name", n0(unnamed)))))
                    .child(hints::OCR.beside(ui::dim(format!("{} OCR rescues", n0(score.summary.ocr_rescues)))))
            }
        }
    }
    fn details(&self, i: usize, cx: &mut Context<Self>) -> Div {
        let run = &self.runs[i];
        let id = run.key.full();
        let mut panel = v_flex().gap(px(8.)).p(px(12.)).bg(theme::color(0x231434)).child(ui::version_line(
            "benchmark-copy",
            id.clone(),
            id,
            false,
        ));
        if let Some(kind) = run.missing_files {
            let target = run.version(kind + 1).to_owned();
            if self.services.model_publish.can_make_phone_files() {
                panel = panel.child(
                    ui::secondary_button("make-files", "Make phone files", Some(IconName::Smartphone))
                        .disabled(self.busy)
                        .on_click(
                            cx.listener(move |p, _, _, cx| p.make_phone_files(kind == ARTWORK, target.clone(), cx)),
                        ),
                );
            } else {
                panel = panel.child(ui::dim("Prepare phone files on a development PC to score this model."))
            }
        }
        if !run.goals.is_empty() {
            panel =
                panel.child(h_flex().gap(px(14.)).flex_wrap().children(run.goals.iter().enumerate().map(|(k, g)| {
                    let sample = g
                        .sample
                        .map(|(n, total)| format!("{} / {}", n0(n), n0(total)))
                        .unwrap_or_else(|| "Count unavailable".into());
                    v_flex()
                        .gap(px(2.))
                        .child(ui::dim(self.labels()[k]))
                        .child(ui::muted(format!("{sample} · {}", g.gap())))
                })));
            panel = panel.child(self.run_notes(run));
            if i > 0 && !self.runs[i - 1].goals.is_empty() && !run.comparable {
                panel = panel.child(
                    ui::dim("Different samples or candidate lists. Change unavailable.").text_color(theme::warning()),
                )
            }
        }
        panel
    }
}
fn column(i: usize, size: usize) -> Div {
    match i {
        0 => v_flex().w(px(175.)).flex_none(),
        x if x == size + 1 => v_flex().items_end().w(px(66.)).flex_none(),
        _ => v_flex().items_end().flex_1().min_w_0().text_right(),
    }
}
fn legend(color: Hsla, label: &'static str) -> Div {
    h_flex().gap(px(6.)).child(div().size(px(7.)).rounded_full().bg(color)).child(ui::dim(label))
}
