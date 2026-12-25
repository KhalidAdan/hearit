//! The normalize pass: deterministic text-to-speakable-text rewriting, run
//! on the WHOLE grabbed text BEFORE the sentence splitter (friction #5 made
//! that placement non-negotiable — half its bug was our splitter fracturing
//! on dots this pass removes).
//!
//! Every rule was earned by listening: each cites its entry in
//! docs/friction.md, and that entry's literal example is a test below.
//! Order is load-bearing (friction #4 + #1: the dash rule must turn
//! "$5–10 million" into "$5 to 10 million" before the currency rule can
//! wrap it). The list IS the documentation.
//!
//! What this refuses to be: it never touches plain words — that's the
//! future dictionary's turf (word-level, user-editable). This is the
//! pattern layer: symbols, digits, punctuation-as-speech. numbers.rs runs
//! right after it and turns what digits remain into words.

use fancy_regex::{Captures, Regex};
use std::sync::LazyLock;

/// What to find, and what to say instead.
pub type Rule = (Regex, fn(&Captures) -> String);

pub fn rule(find: &str, say: fn(&Captures) -> String) -> Rule {
    (Regex::new(find).expect("a rule's pattern is valid"), say)
}

pub fn rewrite(text: &str, rules: &[Rule]) -> String {
    rules.iter().fold(text.to_string(), |text, (find, say)| {
        find.replace_all(&text, say).into_owned()
    })
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    vec![
        // #5 "U.S." → "U S": dotted initialisms read as sentence ends, both
        // by the voice and by our own splitter. Uppercase single letters
        // only — narrow on purpose.
        rule(r"\b(?:[A-Z]\.){2,}", |m| {
            m[0].replace('.', " ").trim_end().to_string()
        }),
        // #5 The handful of dotted abbreviations that fracture the splitter
        // but aren't single capital letters. A list, not a pattern — each is
        // a word we know how English speaks. Grows only when heard.
        rule(r"(?i)\be\.g\.", |_| "for example".into()),
        rule(r"(?i)\bi\.e\.", |_| "that is".into()),
        rule(r"\bPh\.D\.", |_| "P H D".into()),
        rule(r"(?i)\bvs\.", |_| "versus".into()),
        // #4 "July 30–31" → "July 30 to 31". True en/em dashes between
        // digits are ranges. ASCII hyphens are deliberately untouched:
        // "well-known" must never become "well to known", and 2019-01-01 is
        // ambiguous.
        rule(r"(\d)\s*[–—]\s*(?=\d)", |m| format!("{} to ", &m[1])),
        // #1 "$60 million" → "60 million dollars". The $ moves to the end
        // and becomes a word, wrapping any scale word and any range the
        // previous rule produced ("$5 to 10 million" → "5 to 10 million
        // dollars").
        rule(
            r"(?i)\$(\d[\d,]*(?:\.\d+)?(?:\s+to\s+\d[\d,]*(?:\.\d+)?)?(?:\s+(?:thousand|million|billion|trillion))?)\b",
            |m| format!("{} dollars", &m[1]),
        ),
        // #6 "PR #1000" → "PR number 1000". A hash flanking digits means
        // "number" in English.
        rule(r"#(?=\d)", |_| "number ".into()),
        // #2 #3 "3.5" → "3 point 5", "v0.1.2" → "v0 point 1 point 2". One
        // rule for decimals AND version strings: any dot flanked by digits
        // becomes "point". No float parsing, no special cases.
        rule(r"(?<=\d)\.(?=\d)", |_| " point ".into()),
        // #4 Remaining en/em dashes are prose dashes — the author holding
        // two clauses apart. A dash is a breath, so it becomes a comma
        // instead of vanishing and welding the clauses together.
        rule(r"\s*[–—]+\s*", |_| ", ".into()),
        // Hygiene: the rewrites above can leave doubled spaces.
        rule(r" {2,}", |_| " ".into()),
    ]
});

/// Grabbed text in, speakable text out. Pure, ordered, microseconds.
pub fn normalize(text: &str) -> String {
    rewrite(text, &RULES)
}

// Every test's input is a literal example from docs/friction.md — the file
// that justifies each rule also proves it. When a new entry lands there, its
// example lands here first, red, then the rule makes it green.
#[cfg(test)]
mod tests {
    use super::normalize;

    #[test]
    fn friction_1_currency_reads_forward() {
        assert_eq!(
            normalize("raised $60 million in funding"),
            "raised 60 million dollars in funding"
        );
        assert_eq!(normalize("costs $60"), "costs 60 dollars");
    }

    #[test]
    fn friction_2_decimals_keep_their_point() {
        assert_eq!(normalize("up 3.5% this year"), "up 3 point 5% this year");
    }

    #[test]
    fn friction_3_version_numbers_keep_their_dots() {
        assert_eq!(
            normalize("hearit v0.1.2 shipped"),
            "hearit v0 point 1 point 2 shipped"
        );
    }

    #[test]
    fn friction_4_digit_ranges_say_to() {
        assert_eq!(normalize("On July 30–31, 2026"), "On July 30 to 31, 2026");
    }

    #[test]
    fn friction_4_prose_dashes_become_a_breath_not_silence() {
        assert_eq!(
            normalize("the key — finally — works"),
            "the key, finally, works"
        );
        assert_eq!(normalize("one thought—another"), "one thought, another");
    }

    #[test]
    fn friction_5_dotted_initialisms_stop_ending_sentences() {
        assert_eq!(
            normalize("U.S. President Donald Trump"),
            "U S President Donald Trump"
        );
        assert_eq!(
            normalize("pauses, e.g. this one"),
            "pauses, for example this one"
        );
    }

    #[test]
    fn friction_6_a_hash_before_a_number_is_number() {
        assert_eq!(normalize("PR #1000 landed"), "PR number 1000 landed");
    }

    #[test]
    fn rules_compose_in_order() {
        assert_eq!(
            normalize("a $5–10 million round"),
            "a 5 to 10 million dollars round"
        );
    }

    #[test]
    fn hyphens_are_not_dashes() {
        assert_eq!(normalize("a well-known fix"), "a well-known fix");
    }

    #[test]
    fn thousands_separators_pass_through() {
        assert_eq!(normalize("about 60,000 people"), "about 60,000 people");
    }

    #[test]
    fn percent_is_left_for_the_numbers() {
        assert_eq!(normalize("50% done"), "50% done");
    }

    #[test]
    fn speaking_twice_must_not_drift() {
        let once = normalize("U.S. raised $5–10 million for v0.1.2, PR #1000 — up 3.5%");
        assert_eq!(normalize(&once), once);
    }
}
