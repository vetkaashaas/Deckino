use super::*;
struct Lesson {
    question: &'static str,
    intro: &'static str,
    sample: &'static str,
    groups: &'static [(usize, &'static str, &'static str)],
    takeaway: &'static str,
    rows: &'static [(&'static str, &'static str, &'static str, &'static str, &'static str)],
    more: &'static str,
    terms: &'static [(&'static str, &'static str)],
}
fn lesson(tab: usize) -> Lesson {
    match tab {
        PIPELINE => Lesson {
            question: "Did the scanner name the right card?",
            intro: "The finder locates the card. The recognizer tries to name it. This score covers the whole scan. The set gets its own test.",
            sample: "10 card photos and 2 empty frames",
            groups: &[
                (8, "correct names", "yes"),
                (1, "wrong name", "no"),
                (1, "no name", "skip"),
                (2, "empty frames ignored", "empty"),
            ],
            takeaway: "The scanner named 8 cards correctly. It also left both empty frames alone, so it got 10 of the 12 photos right overall.",
            rows: &[
                (
                    "Correct card names",
                    "Of all photos with a card, how many got the right name? A missed card still counts in the total.",
                    "8 of 10",
                    "80%",
                    "",
                ),
                (
                    "Wrong names",
                    "How many cards did the scanner name incorrectly? This is a count. A skipped card doesn’t count as a wrong name.",
                    "1 card",
                    "1 mistake",
                    "",
                ),
                (
                    "No name",
                    "How often did a real card get no answer? The scanner may have missed it or found it without recognizing it.",
                    "1 of 10",
                    "10%",
                    "",
                ),
                (
                    "Empty frames rejected",
                    "How often did the scanner correctly ignore a photo with no card in it? Only empty photos count here.",
                    "2 of 2",
                    "100%",
                    "",
                ),
                (
                    "Overall accuracy",
                    "Count the correct names and the correctly ignored empty frames together. Divide by all the photos.",
                    "10 of 12",
                    "83.33%",
                    "Higher is better",
                ),
            ],
            more: "Scan results and photo review",
            terms: &[
                (
                    "Finder + recognizer",
                    "Each pipeline row tests a pair of models. F is the finder and R is the recognizer. “Both models” tracks pairs over time. The other views hold one model fixed.",
                ),
                (
                    "Artwork and OCR",
                    "An artwork match uses the picture. OCR means reading printed text. If the picture leaves two close matches and the printed title settles it, that’s an OCR rescue.",
                ),
                (
                    "Missed or found without a name",
                    "A miss means the finder couldn’t locate the card. If it located the card but the scanner couldn’t name it, that’s a different way to end up with no name.",
                ),
                (
                    "Wrong card overall",
                    "A wrong name on any photo counts, even if the photo was empty. In this example that’s 1 of 12, or 8.33%.",
                ),
                (
                    "Fixed, regressed and unchanged",
                    "A fix means the previous run failed on a photo and the selected run got it right. A regression is the reverse. Unchanged means both were right or both failed. Three fixes and two regressions leave the selected run one photo ahead.",
                ),
                ("Inconclusive", "A small lead can happen by chance. It means these photos don’t give a clear winner."),
                (
                    "Accuracy by session",
                    "A session is a batch of photos from one folder. Checking batches separately can reveal a problem such as glare that the overall average hides.",
                ),
            ],
        },
        EXTRACTOR => Lesson {
            question: "Did the finder spot the card and line up its corners?",
            intro: "The finder decides whether there’s a card in the photo and marks its four corners. This test doesn’t ask it to name the card.",
            sample: "10 card photos and 2 empty frames",
            groups: &[
                (9, "found", "yes"),
                (1, "missed", "skip"),
                (1, "false find", "no"),
                (1, "empty frame ignored", "empty"),
            ],
            takeaway: "The finder spotted 9 of the 10 cards. It also mistook a shape on the desk for a card in one of the two empty photos.",
            rows: &[
                (
                    "Cards found",
                    "How many real cards did the finder spot? This is also called recall.",
                    "9 of 10",
                    "90%",
                    "",
                ),
                (
                    "False finds",
                    "How often did the finder see a card in an empty photo? Only the two empty photos count here.",
                    "1 of 2",
                    "50%",
                    "",
                ),
                (
                    "Corner error",
                    "How far did the predicted corners land from the marked ones? Average the four distances and compare with the card’s diagonal, from one corner to the opposite corner.",
                    "5 pixels off a 500-pixel diagonal",
                    "1%",
                    "Lower is better",
                ),
                (
                    "Median corner error",
                    "Line up the found cards from best crop to worst. The middle card shows a typical error. Misses are left out.",
                    "For 9 found cards",
                    "5th in order",
                    "Lower is better",
                ),
                (
                    "Mean error (capped)",
                    "Average the errors across all real cards. A miss or an error above 10% counts as 10%, so one bad crop can only add so much.",
                    "9 at 1% and 1 miss",
                    "1.9%",
                    "Lower is better",
                ),
            ],
            more: "Training checks and crop quality",
            terms: &[
                (
                    "Corner error breakdown",
                    "Each bar counts photos within one error range. A bar marked 0.5–0.75 covers errors from 0.5% up to, but below, 0.75% of the card’s diagonal. Missed cards have a separate bar.",
                ),
                (
                    "Presence precision",
                    "Of everything the finder called a card, how much really was a card? Here, 9 real cards and 1 false alarm make 9 out of 10 correct.",
                ),
                (
                    "Mean and 95th percentile error",
                    "The mean is the average corner error. A 95th percentile error of 4% means about 95 out of 100 corner estimates were off by 4% of the diagonal or less.",
                ),
                (
                    "All corners within 4%",
                    "All four corners have to be close enough. If one corner is 6% off, the photo fails even if the other three are perfect.",
                ),
                (
                    "Valid outline and successful warp",
                    "A valid outline joins the four corners without crossing the edges. A successful warp means the finder also straightened the accepted card into a usable image.",
                ),
                (
                    "Metric checks and calibration",
                    "Metric checks ask whether the required targets passed together. Calibration checks the rule for trusting a detection. Provisional means more evidence is needed.",
                ),
                (
                    "Test coverage and conditions",
                    "Coverage here asks whether there were enough real photos with cards and without them. Conditions checks whether performance held up across different lighting, backgrounds and other situations. The training report uses a separate test set.",
                ),
            ],
        },
        ARTWORK => Lesson {
            question: "Can the artwork tell us the card’s name?",
            intro: "This test starts with corners marked by hand so a poor crop can’t hide how well the recognizer matches artwork.",
            sample: "10 photos, 8 automatic answers",
            groups: &[(7, "correct answers", "yes"), (1, "wrong answer", "no"), (2, "skipped", "skip")],
            takeaway: "The recognizer’s first guess was right on both skipped photos. It had 9 correct first guesses, but only gave 8 answers.",
            rows: &[
                (
                    "First choice",
                    "How often was the right card at the top of the list? Even a guess the recognizer kept to itself counts.",
                    "9 correct guesses",
                    "9 of 10 · 90%",
                    "",
                ),
                (
                    "Top five",
                    "Was the right card anywhere in the five closest matches? Suppose it came second on the one photo with a wrong answer.",
                    "10 of 10",
                    "100%",
                    "",
                ),
                (
                    "Precision",
                    "Of the names the recognizer accepted, how many were right? Leave out the two photos it skipped.",
                    "7 of 8 answers",
                    "87.5%",
                    "",
                ),
                (
                    "Auto coverage",
                    "How often did the recognizer accept a match? Count both right and wrong answers, then divide by all card photos.",
                    "8 of 10 photos",
                    "80%",
                    "",
                ),
                (
                    "Recognition margin",
                    "Subtract the best wrong card’s score from the right card’s score. A negative result means a wrong match ranked higher.",
                    "0.85 minus 0.60",
                    "+0.25",
                    "Higher is better",
                ),
            ],
            more: "Reading the artwork test",
            terms: &[
                (
                    "Accepted or skipped",
                    "An accepted answer is a match the recognizer is willing to use. If it skips, the full scanner may still read the title and get the right name.",
                ),
                (
                    "Why check coverage and precision together?",
                    "A recognizer could answer only the easiest photo and get 100% precision. It would still leave 9 of 10 photos unanswered.",
                ),
                (
                    "Margin breakdown",
                    "The bars count photos by how far ahead the correct match was. Scores below zero mean another card won. Larger positive gaps mean the right artwork stood out more clearly.",
                ),
                (
                    "Weakest group",
                    "Training reports also show which group had the fewest correct first choices. A high average can hide a problem with a group such as tokens. These reports use separate test photos.",
                ),
            ],
        },
        _ => Lesson {
            question: "Can the model tell reprints apart?",
            intro: "A card can appear in several sets. The model ranks its guesses, then decides whether it’s sure enough to pick a set automatically.",
            sample: "10 photos, 8 automatic answers",
            groups: &[(7, "correct answers", "yes"), (1, "wrong answer", "no"), (2, "skipped", "skip")],
            takeaway: "On both skipped photos, the model’s first guess was right. That gives it 9 right guesses in all, but only 7 correct automatic answers.",
            rows: &[
                (
                    "First choice",
                    "How often did the right set come first? Include the photos where the model was too unsure to answer.",
                    "9 correct guesses",
                    "9 of 10 · 90%",
                    "",
                ),
                (
                    "Auto coverage",
                    "How often did the model pick a set automatically? Even a wrong answer counts as an answer.",
                    "8 of 10 photos",
                    "80%",
                    "",
                ),
                (
                    "Precision",
                    "When the model picked a set, how often was it right? Only the 8 automatic answers count here.",
                    "7 of 8 answers",
                    "87.5%",
                    "",
                ),
                (
                    "Confident errors",
                    "How many automatic choices picked the wrong set? This is a count. Skips don’t add to it.",
                    "8 answers − 7 right",
                    "1 mistake",
                    "",
                ),
                (
                    "First choice under 180 px",
                    "Look only at photos where the card is less than 180 pixels wide. Was the first guess right on those smaller cards?",
                    "3 of 4 small cards",
                    "75%",
                    "",
                ),
                (
                    "Exact printing",
                    "Did the first guess match the specific version, including the collector number? This test also includes cards with just one possible set.",
                    "Right set, #42 vs #43",
                    "Wrong printing",
                    "Higher is better",
                ),
            ],
            more: "Confidence, printing choices and the tray",
            terms: &[
                (
                    "Multi-set photos",
                    "Two or more sets are possible for the same card. The five goals above use these photos. The small-card goal uses only the ones under 180 pixels wide.",
                ),
                (
                    "Answered or declined",
                    "Answered means the model made its own choice. Declined means it skipped the photo. The app may still use the catalogue’s default set.",
                ),
                (
                    "90% cutoff",
                    "The Toolbox uses the model’s confidence to decide when to answer. A score of 89% falls short and 91% clears the cutoff. A confident answer can still be wrong.",
                ),
                (
                    "Confidence scale",
                    "This setting turns the model’s scores into a confidence estimate. Changing it can make the model answer more or less often. Check coverage and precision together.",
                ),
                (
                    "Candidate printings",
                    "The breakdown groups photos by how many versions could match. The 5+ group has at least five possible printings, which can include several from the same set. Each bar shows the selected measure within that group. For example, Auto coverage shows how many got an automatic answer.",
                ),
                (
                    "Printing score margin",
                    "The right printing’s score minus the strongest wrong one. If the right version scores 0.7 and another scores 0.8, the gap is −0.1 and the wrong one leads.",
                ),
                (
                    "Correct set in tray",
                    "Did the final set in the app match the real card, even if the catalogue supplied the answer? An app replay records this. Exact printing in tray also checks the specific version.",
                ),
            ],
        },
    }
}
const SHARED: &[(&str, &str)] = &[
    (
        "Goals and scores",
        "A goal is the target for one measurement. “Met” counts how many targets a run reached. A result of 3 / 5 means it passed three checks. An unscored model has no result yet.",
    ),
    (
        "Needed to meet goal",
        "This keeps the same number of examples. With 18 right out of 20 and a goal of 95%, you need 19 right. That’s one more correct result. For errors, the table shows how many fewer you need.",
    ),
    (
        "Change from the previous run",
        "History compares each run to the one trained immediately before it, even after sorting. An arrow shows which way the number moved. Green means better, so fewer errors get a green down arrow. A dash means unchanged. N/A means a result is missing or the samples differ.",
    ),
    (
        "Percentage points (pp)",
        "Going from 90% to 93% adds 3 percentage points. Mistake counts change in whole numbers. A score can improve and still miss its goal.",
    ),
    (
        "Exploring a run",
        "Select a point or a table row to see that run’s results. Select it again to return to the latest scored run.",
    ),
    (
        "Trend and breakdown",
        "Trend tracks one measure across runs. The dashed line marks the goal. Choose a goal to plot it. Breakdown groups the selected run’s results and shows how they compare.",
    ),
    (
        "Reading the limits",
        "≥ means at least. ≤ means at most. Both include the exact target. Passing on these photos doesn’t guarantee the same results on new ones.",
    ),
];

impl ModelBenchmarksPage {
    pub(super) fn metric_guide(&self) -> Stateful<Div> {
        let l = lesson(self.tab);
        let example = ui::section(None, None, vec![])
            .gap(px(12.))
            .bg(theme::color(0x251538))
            .child(
                h_flex()
                    .justify_between()
                    .child(ui::dim("EXAMPLE").text_color(theme::lavender()))
                    .child(ui::heading(l.sample, 17.)),
            )
            .child(h_flex().gap(px(20.)).flex_wrap().children(l.groups.iter().map(|&(n, label, kind)| {
                let (tone, symbol) = match kind {
                    "yes" => (theme::success(), "✓"),
                    "no" => (theme::danger(), "×"),
                    "skip" => (theme::lavender(), "–"),
                    _ => (theme::text_dim(), "□"),
                };
                v_flex()
                    .gap(px(6.))
                    .child(h_flex().gap(px(4.)).children((0..n).map(|_| {
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(24.))
                            .h(px(32.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(tone.opacity(0.6))
                            .bg(tone.opacity(0.13))
                            .text_color(tone)
                            .child(symbol)
                    })))
                    .child(ui::dim(format!("{n} {label}")).text_color(tone))
            })))
            .child(ui::muted(l.takeaway));
        let goals = self.runs.iter().find(|r| !r.goals.is_empty()).map(|r| r.goals.as_slice()).unwrap_or_default();
        let mut body = v_flex()
            .id(("benchmark-guide-body", self.tab))
            .gap(px(10.))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(ui::heading(l.question, 24.))
            .child(ui::muted(l.intro))
            .child(example);
        for (i, &(name, desc, math, result, custom)) in l.rows.iter().enumerate() {
            let target = goals.get(i).map(|g| format!("Goal · {}", g.target_label())).unwrap_or_else(|| custom.into());
            body = body.child(
                h_flex()
                    .flex_none()
                    .gap(px(15.))
                    .py(px(10.))
                    .border_b_1()
                    .border_color(theme::hairline())
                    .child(
                        v_flex()
                            .w(px(200.))
                            .flex_none()
                            .gap(px(4.))
                            .child(ui::heading(name, 16.))
                            .child(ui::dim(target).text_color(theme::lavender())),
                    )
                    .child(ui::muted(desc).flex_1().min_w_0().whitespace_normal())
                    .child(
                        v_flex()
                            .items_end()
                            .w(px(210.))
                            .gap(px(4.))
                            .child(ui::dim(math).text_right())
                            .child(ui::heading(result, 16.)),
                    ),
            );
        }
        for (title, terms) in [(l.more, l.terms), ("How to read goals and changes", SHARED)] {
            body = body.child(ui::heading(title, 20.).mt(px(10.)).text_color(theme::lavender()));
            for &(title, text) in terms {
                body = body.child(
                    h_flex()
                        .flex_none()
                        .gap(px(18.))
                        .py(px(6.))
                        .items_start()
                        .child(ui::heading(title, 15.).w(px(210.)).flex_none())
                        .child(ui::muted(text).flex_1().min_w_0().whitespace_normal()),
                );
            }
        }
        body
    }
}
