//! Each metric carries its own explanation. Some labels, such as precision, have different
//! meanings on the card and set pages.
use super::*;
use gpui_kit::component::tooltip::Tooltip;

#[derive(Clone, Copy)]
pub(super) struct Metric {
    pub title: &'static str,
    explanation: &'static str,
}

const fn metric(title: &'static str, explanation: &'static str) -> Metric {
    Metric { title, explanation }
}

impl Metric {
    pub fn heading(self) -> Div {
        self.beside(ui::heading(self.title, 15.))
    }

    pub fn beside(self, label: Div) -> Div {
        h_flex().min_w_0().gap(px(4.)).child(label.min_w_0()).child(
            div()
                .id(self.title)
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .size(px(20.))
                .rounded_full()
                .cursor_pointer()
                .text_color(theme::text_dim())
                .hover(|el| el.text_color(theme::lavender()).bg(theme::tint_strong()))
                .child(ui::icon(IconName::Info).size(px(14.)))
                .tooltip(move |window, cx| {
                    Tooltip::element(move |_, _| {
                        v_flex()
                            .w(px(306.))
                            .py(px(6.))
                            .gap(px(5.))
                            .whitespace_normal()
                            .child(ui::heading(self.title, 15.))
                            .child(div().text_size(px(13.)).child(self.explanation))
                    })
                    .build(window, cx)
                })
                .on_click(move |_, _, cx| {
                    drop(events::message(cx, self.title, self.explanation));
                }),
        )
    }
}

pub(super) const CARD_NAME: Metric = metric(
    "Correct card name",
    "Of all photos with a card, how often did the whole scanner give the right name? Missed cards count \
        against it. Higher means fewer rescans or corrections. The set is checked separately.",
);
pub(super) const WRONG_NAMES: Metric = metric(
    "Wrong names",
    "How many real cards were mistaken for a different card? Aim for zero. A wrong name can quietly put a different \
        card in the collection.",
);
pub(super) const NO_NAME: Metric = metric(
    "No name",
    "How often did a real card get no answer? The scanner either missed the card or couldn’t name it. \
        Lower means fewer retries, as long as wrong names stay low too.",
);
pub(super) const REJECTIONS: Metric = metric(
    "Correct rejections",
    "When there’s no card in view, how often does the scanner leave the frame alone? Higher means fewer \
        false scans as you move between cards.",
);
pub(super) const OVERALL: Metric = metric(
    "Overall accuracy",
    "This counts both correct card names and correctly ignored empty photos. Higher is better, but lots \
        of easy empty photos can hide missed cards. Check the card-only result too.",
);
pub(super) const WRONG_OVERALL: Metric = metric(
    "Wrong card",
    "How often did the scanner give an incorrect name across all photos, including empty ones? Lower \
        means fewer incorrect entries to fix. Giving no answer is counted separately.",
);
pub(super) const MISSED: Metric = metric(
    "Missed by finder",
    "A card was in the photo, but the finder missed it. Fewer misses give the recognizer more chances to \
        get the name right.",
);
pub(super) const UNNAMED: Metric = metric(
    "Found without a name",
    "The scanner found the card but couldn’t identify it. Fewer failures here mean fewer manual searches \
        after a successful crop.",
);
pub(super) const OCR: Metric = metric(
    "Title reader rescues",
    "How many correct names came from reading the printed title when the artwork alone didn’t settle the \
        answer? More rescues can help, but fewer may also mean the artwork model improved. Check overall accuracy.",
);
pub(super) const FOUND: Metric = metric(
    "Cards found",
    "Out of all real cards, how many did the finder locate? If it misses the card, the scanner never gets \
        to read it. Higher means fewer times you have to reposition the card.",
);
pub(super) const FALSE_FINDS: Metric = metric(
    "False finds",
    "Out of the empty photos, how often did the finder see a card where there was none? Lower is better. \
        It keeps the scanner from trying to read your desk or a sleeve.",
);
pub(super) const MEDIAN: Metric = metric(
    "Median corner error",
    "For cards the finder located, half had a smaller average corner error and half had a larger one. \
        Lower means a more accurate crop on a typical scan. Misses are excluded.",
);
pub(super) const CAPPED: Metric = metric(
    "Capped mean corner error",
    "Average distance from the marked corners, measured against the card’s diagonal. A miss or a very \
        large error counts as 10%. Lower means fewer missed or badly cropped cards.",
);
pub(super) const ART_FIRST: Metric = metric(
    "First artwork",
    "How often was the recognizer’s first guess the right card, even if it wasn’t confident enough to \
        answer? Higher means the artwork alone more often points to the right name.",
);
pub(super) const ART_TOP5: Metric = metric(
    "Top five",
    "How often was the right card among the five closest matches? A high score means the title reader has \
        a better chance of picking the right card from that shortlist.",
);
pub(super) const ART_PRECISION: Metric = metric(
    "Precision",
    "When the recognizer accepted a match, how often was it right? Higher means you can trust more of the \
        names it supplies. Skipped photos don’t count here, so check coverage too.",
);
pub(super) const ART_COVERAGE: Metric = metric(
    "Automatic coverage",
    "How often did the recognizer accept an artwork match? Correct and incorrect matches both count. \
        Higher means less reliance on the title reader, provided precision stays high.",
);
pub(super) const ART_MARGIN: Metric = metric(
    "Artwork score margin",
    "On average, how far ahead of the strongest wrong match was the right card? A positive gap favours \
        the right card. A larger gap makes similar artwork easier to tell apart.",
);
pub(super) const WEAKEST: Metric = metric(
    "Weakest group",
    "The lowest first-choice accuracy among the groups in this test, such as tokens. Raising this score \
        helps prevent a good average from hiding one group that scans poorly.",
);
pub(super) const PRESENCE: Metric = metric(
    "Presence precision",
    "When the finder claimed there was a card, how often was one actually there? Higher means fewer false \
        alarms among the photos it sends on for recognition.",
);
pub(super) const RECALL: Metric = metric(
    "Recall",
    "Of the test photos that contain a card, how many did the finder spot? Higher means fewer real cards \
        are overlooked before the scanner tries to read them.",
);
pub(super) const MEAN: Metric = metric(
    "Mean corner error",
    "How far off were the predicted corners on average, as a share of the card’s diagonal? Lower means \
        the crop is less likely to cut off the name, set symbol or collector number.",
);
pub(super) const P95: Metric = metric(
    "95th percentile error",
    "About 95 out of 100 corner estimates were this close or closer to the marked corner. Lower means \
        even the harder scans usually get a usable crop.",
);
pub(super) const FOUR: Metric = metric(
    "All corners within 4%",
    "A photo passes only if every corner is within 4% of the card’s diagonal from its marked position. \
        Higher means fewer crops spoiled by one badly placed corner.",
);
pub(super) const OUTLINE: Metric = metric(
    "Valid outline",
    "How often did the four predicted corners form a usable four-sided shape? Higher means fewer twisted \
        or impossible crops. A valid shape can still be slightly off.",
);
pub(super) const WARP: Metric = metric(
    "Successful warp",
    "Of the real cards the finder accepted, how often did straightening the photo produce a well-aligned \
        card? Higher means the next model sees less distortion in the artwork and text.",
);
pub(super) const TRAY: Metric = metric(
    "Correct set in tray",
    "Did the scanner put the right set in the tray, including when it used the catalogue’s default \
        choice? Higher means fewer sets to correct by hand. Only an Expo replay records this final choice.",
);
pub(super) const SET_FIRST: Metric = metric(
    "First-choice set",
    "How often did the model rank the right set first, even when it was too unsure to choose it \
        automatically? Higher means it can tell more reprints apart before the app decides whether to trust it.",
);
pub(super) const SET_COVERAGE: Metric = metric(
    "Automatic coverage",
    "Of photos with several possible sets, how often did the model feel sure enough to pick one? Higher \
        means fewer catalogue defaults. Check precision too, because a confident wrong answer also counts here.",
);
pub(super) const SET_PRECISION: Metric = metric(
    "Precision",
    "When the model chose a set automatically, how often was it right? Higher means fewer incorrect sets \
        to fix. It can get 100% by answering only easy cases, so check coverage alongside it.",
);
pub(super) const SET_ERRORS: Metric = metric(
    "Confident errors",
    "How many automatic set choices were wrong? Aim for zero. Even a high percentage can hide mistakes \
        that put the wrong printing in your collection.",
);
pub(super) const SMALL: Metric = metric(
    "Small cards",
    "How often was the first set guess correct when the card was under 180 pixels wide in the photo? \
        Higher means the model can still read small details when you hold the card farther away.",
);
pub(super) const ANSWERED: Metric = metric(
    "Answered",
    "How many photos got an automatic set choice? More answers on the same sample mean less reliance on \
        catalogue defaults, provided confident errors stay low.",
);
pub(super) const DECLINED: Metric = metric(
    "Declined",
    "The model was too unsure to choose a set. The app may use a catalogue default instead. Fewer \
        declines help when the extra choices are also correct.",
);
pub(super) const EXACT: Metric = metric(
    "Exact printing",
    "Did the choice match the specific printing, including the collector number? Two versions can share a \
        set and artwork. Higher means fewer variants to correct in your collection.",
);
pub(super) const SCALE: Metric = metric(
    "Confidence scale",
    "This setting converts the model’s scores into confidence. It affects how often a choice clears the \
        cutoff. A bigger number doesn’t mean a better model. Look for high precision and coverage together.",
);
pub(super) const SET_MARGIN: Metric = metric(
    "Printing score margin",
    "How far ahead of the closest wrong printing was the right one? A larger positive gap means the model \
        separates similar printings more clearly. A negative gap means another printing ranked higher.",
);
pub(super) const SESSIONS: Metric = metric(
    "Accuracy by session",
    "How often did each version get the right result in the same batch of photos? A low score in one \
        session can reveal trouble with a particular camera angle, background or lighting.",
);
pub(super) const PAIRED: Metric = metric(
    "Comparing the same photos",
    "A fix means the selected run got a photo right that the previous run missed. A regression means the reverse. More fixes than \
        regressions is encouraging. An inconclusive result means this sample doesn’t clearly favour either version.",
);
pub(super) const GAP: Metric = metric(
    "Gap to goal",
    "How far the result is from the target. Going from 93% to 95% takes 2 percentage points. The extra \
        count assumes the same sample size. Meeting the goal here doesn’t guarantee the same result on new scans.",
);
pub(super) const CHECKS: Metric = metric(
    "Metric checks",
    "Did the finder meet the accuracy and cropping targets together? This helps ensure a strong score in \
        one area doesn’t hide a serious weakness in another.",
);
pub(super) const CALIBRATION: Metric = metric(
    "Calibration",
    "The finder needs a rule for when to trust a detection. Calibration checks how to set that rule. A \
        provisional result still needs more evidence before you can rely on it.",
);
pub(super) const TEST_COVERAGE: Metric = metric(
    "Test coverage",
    "Did the test include enough real camera photos with and without cards, from different sources? A \
        wider range makes a good result more convincing.",
);
pub(super) const CONDITIONS: Metric = metric(
    "Conditions",
    "Optional tags help reveal problems with glare, lighting or sleeves. New evaluations count every \
        test photo toward accuracy and coverage. Older reports keep their original condition checks.",
);
