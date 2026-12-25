//! Digits into words. Kokoro's server did this for us; Caramel-2 reads
//! what it is given, and digits are the one thing it reads badly ("1,250
//! people" came out as "one to two people"). Words, it gets right.
//!
//! Runs after normalize.rs, so "$", "#" and decimal points are words
//! already. American English, the way it is said rather than written: 1984
//! is a year, 1,984 is a quantity, and 0.14 is "zero point one four".

use crate::normalize::{rewrite, rule, Rule};
use std::sync::LazyLock;

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    vec![
        rule(r"(?<=\d)\s?%", |_| " percent".into()),
        // Commas mark a quantity, so this never becomes a year.
        rule(r"\b\d{1,3}(?:,\d{3})+\b", |m| count(&m[0].replace(',', ""))),
        rule(r"\b(\d{1,2}):([0-5]\d)\b", |m| time(&m[1], &m[2])),
        rule(r"\b(\d+)(?:st|nd|rd|th)\b", |m| ordinal(&count(&m[1]))),
        rule(r"\b(\d{1,3}0)s\b", |m| plural(&year(&m[1]))),
        rule(r"\b\d+(?: point \d+)+\b", |m| dotted(&m[0])),
        // "v0", "5G", "GPT4": a letter against a digit is two words.
        rule(r"(?<=[A-Za-z])(?=\d)|(?<=\d)(?=[A-Za-z])", |_| " ".into()),
        rule(r"\b\d{4}\b", |m| year(&m[0])),
        rule(r"\d+", |m| count(&m[0])),
    ]
});

pub fn spell(text: &str) -> String {
    rewrite(text, &RULES)
}

const SMALL: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];
const TENS: [&str; 10] = [
    "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
];

fn words(n: u64) -> String {
    let scaled = |unit: u64, name: &str| {
        let head = format!("{} {name}", words(n / unit));
        match n % unit {
            0 => head,
            rest => format!("{head} {}", words(rest)),
        }
    };
    match n {
        0..20 => SMALL[n as usize].into(),
        20..100 if n.is_multiple_of(10) => TENS[n as usize / 10].into(),
        20..100 => format!("{}-{}", TENS[n as usize / 10], SMALL[n as usize % 10]),
        100..1_000 => scaled(100, "hundred"),
        1_000..1_000_000 => scaled(1_000, "thousand"),
        1_000_000..1_000_000_000 => scaled(1_000_000, "million"),
        1_000_000_000..1_000_000_000_000 => scaled(1_000_000_000, "billion"),
        _ => scaled(1_000_000_000_000, "trillion"),
    }
}

/// A string of digits as a quantity. A leading zero or an absurd length
/// means it's a code, not a quantity, so it is read out digit by digit.
fn count(digits: &str) -> String {
    let code = digits.len() > 15 || (digits.len() > 1 && digits.starts_with('0'));
    match digits.parse() {
        Ok(n) if !code => words(n),
        _ => one_by_one(digits),
    }
}

fn one_by_one(digits: &str) -> String {
    let spoken: Vec<&str> = digits
        .chars()
        .filter_map(|digit| digit.to_digit(10))
        .map(|digit| SMALL[digit as usize])
        .collect();
    spoken.join(" ")
}

/// Two digits after an hour or a century: "oh five", "thirty".
fn pair(digits: &str) -> String {
    match digits.strip_prefix('0') {
        Some(digit) => format!("oh {}", count(digit)),
        None => count(digits),
    }
}

/// 1984 is "nineteen eighty-four", and so is a count of 1984 sheep: close
/// enough. Round thousands, 2001–2009 and anything outside living history
/// read as plain numbers.
fn year(digits: &str) -> String {
    match digits.parse() {
        Ok(1100..=1999 | 2010..=2099) => {
            let (century, rest) = digits.split_at(2);
            match rest {
                "00" => format!("{} hundred", count(century)),
                _ => format!("{} {}", count(century), pair(rest)),
            }
        }
        _ => count(digits),
    }
}

fn time(hour: &str, minutes: &str) -> String {
    match minutes {
        "00" => format!("{} o'clock", count(hour)),
        _ => format!("{} {}", count(hour), pair(minutes)),
    }
}

/// Two parts are a decimal, and what follows the point is read digit by
/// digit. Three or more are a version: whole numbers all the way.
fn dotted(text: &str) -> String {
    let parts: Vec<&str> = text.split(" point ").collect();
    match parts[..] {
        [whole, decimals] => format!("{} point {}", count(whole), one_by_one(decimals)),
        _ => {
            let spoken: Vec<String> = parts.into_iter().map(count).collect();
            spoken.join(" point ")
        }
    }
}

/// "twenty-one" → "twenty-first": only the last word changes.
fn ordinal(words: &str) -> String {
    let last = words.rfind([' ', '-']).map_or(0, |at| at + 1);
    let (head, tail) = words.split_at(last);
    let tail = match tail {
        "one" => "first".into(),
        "two" => "second".into(),
        "three" => "third".into(),
        "five" => "fifth".into(),
        "eight" => "eighth".into(),
        "nine" => "ninth".into(),
        "twelve" => "twelfth".into(),
        tail => match tail.strip_suffix('y') {
            Some(stem) => format!("{stem}ieth"),
            None => format!("{tail}th"),
        },
    };
    format!("{head}{tail}")
}

fn plural(words: &str) -> String {
    match words.strip_suffix('y') {
        Some(stem) => format!("{stem}ies"),
        None => format!("{words}s"),
    }
}

#[cfg(test)]
mod tests {
    use super::spell;
    use crate::normalize::normalize;

    #[test]
    fn quantities() {
        assert_eq!(spell("0 and 7 and 42"), "zero and seven and forty-two");
        assert_eq!(
            spell("1,250 people"),
            "one thousand two hundred fifty people"
        );
        assert_eq!(spell("60,000 people"), "sixty thousand people");
        assert_eq!(spell("PR number 1000"), "PR number one thousand");
        assert_eq!(spell("3000000"), "three million");
    }

    #[test]
    fn years_and_decades() {
        assert_eq!(spell("in 1984"), "in nineteen eighty-four");
        assert_eq!(spell("in 1905"), "in nineteen oh five");
        assert_eq!(spell("in 1900"), "in nineteen hundred");
        assert_eq!(spell("in 2008"), "in two thousand eight");
        assert_eq!(spell("in 2026"), "in twenty twenty-six");
        assert_eq!(spell("the 1990s"), "the nineteen nineties");
        assert_eq!(spell("the 80s"), "the eighties");
        // A comma says it's a quantity.
        assert_eq!(
            spell("1,984 sheep"),
            "one thousand nine hundred eighty-four sheep"
        );
    }

    #[test]
    fn ordinals() {
        assert_eq!(spell("the 1st"), "the first");
        assert_eq!(spell("the 21st"), "the twenty-first");
        assert_eq!(spell("the 12th"), "the twelfth");
        assert_eq!(spell("the 30th"), "the thirtieth");
        assert_eq!(spell("the 100th"), "the one hundredth");
    }

    #[test]
    fn times() {
        assert_eq!(spell("at 10:30"), "at ten thirty");
        assert_eq!(spell("at 9:05"), "at nine oh five");
        assert_eq!(spell("at 7:00"), "at seven o'clock");
    }

    #[test]
    fn codes_are_read_out() {
        assert_eq!(spell("agent 007"), "agent zero zero seven");
        assert_eq!(spell("v0 and 5G"), "v zero and five G");
    }

    // The friction list's examples, all the way to what the voice is given.
    #[test]
    fn the_friction_list_ends_in_words() {
        let spoken = |text: &str| spell(&normalize(text));
        assert_eq!(spoken("$60 million"), "sixty million dollars");
        assert_eq!(spoken("up 3.5%"), "up three point five percent");
        assert_eq!(spoken("3.14"), "three point one four");
        assert_eq!(spoken("v0.1.2"), "v zero point one point two");
        assert_eq!(spoken("torch 2.11.0"), "torch two point eleven point zero");
        assert_eq!(
            spoken("On July 30–31, 2026"),
            "On July thirty to thirty-one, twenty twenty-six"
        );
        assert_eq!(spoken("$3.99"), "three point nine nine dollars");
        assert_eq!(spoken("PR #1000"), "PR number one thousand");
    }

    #[test]
    fn words_are_left_alone() {
        let text = "A well-known fix, and \"nothing\" to spell.";
        assert_eq!(spell(text), text);
    }
}
