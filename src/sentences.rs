//! The sentence splitter. The streaming unit is the sentence: the voice
//! makes fewest mistakes on short text, and a new selection never waits
//! behind more than one. Regex, not NLP — an abbreviation edge case costs a
//! slightly odd pause, never a wrong word.

use fancy_regex::Regex;
use std::sync::LazyLock;

/// A wall of text with no punctuation still has to stream, so it is carved
/// at the last space before this many characters.
const MAX: usize = 400;

/// Fragments shorter than this ("No.", "Dr.") ride with the previous
/// sentence instead of costing a whole trip to the voice each.
const MIN: usize = 24;

static SENTENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[^.!?…]+[.!?…]+["')\]]*\s*|[^.!?…]+$"#).expect("the pattern is valid")
});

/// Empty when there is nothing in the text that could be said.
pub fn split(text: &str) -> Vec<String> {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut sentences: Vec<String> = Vec::new();
    for piece in SENTENCE
        .find_iter(&flat)
        .flatten()
        .flat_map(|m| carve(m.as_str()))
    {
        match sentences.last_mut() {
            Some(previous) if piece.chars().count() < MIN => {
                previous.push(' ');
                previous.push_str(piece);
            }
            _ => sentences.push(piece.to_string()),
        }
    }
    sentences.retain(|sentence| sentence.contains(char::is_alphanumeric));
    sentences
}

/// One sentence, in pieces of at most MAX characters.
fn carve(sentence: &str) -> Vec<&str> {
    let mut rest = sentence.trim();
    let mut pieces = Vec::new();
    while let Some((cap, _)) = rest.char_indices().nth(MAX) {
        // A space in the first few words would leave a stub: cut mid-word.
        let at = rest[..cap].rfind(' ').filter(|&at| at > 40).unwrap_or(cap);
        let (piece, after) = rest.split_at(at);
        pieces.push(piece);
        rest = after.trim_start();
    }
    if !rest.is_empty() {
        pieces.push(rest);
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sentence_keeps_its_closing_marks() {
        assert_eq!(
            split("He said \"this is the end of it.\" Then he left us\nall   standing there!"),
            [
                "He said \"this is the end of it.\"",
                "Then he left us all standing there!"
            ]
        );
    }

    #[test]
    fn fragments_ride_with_the_previous_sentence() {
        assert_eq!(
            split("Nobody expected the answer. No. Not even Dr. Who."),
            ["Nobody expected the answer. No. Not even Dr. Who."]
        );
        // The first one has nobody to ride with.
        assert_eq!(split("No."), ["No."]);
    }

    #[test]
    fn a_wall_of_text_is_carved_at_spaces() {
        let wall = "word ".repeat(200);
        let pieces = split(&wall);
        assert_eq!(pieces.join(" "), wall.trim());
        assert!(pieces.len() > 1);
        assert!(pieces.iter().all(|piece| piece.chars().count() <= MAX));
    }

    #[test]
    fn no_spaces_and_no_ascii_still_carve() {
        let pieces = split(&"é".repeat(MAX + 100));
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0].chars().count(), MAX);
    }

    #[test]
    fn punctuation_alone_is_nothing_to_say() {
        assert!(split("... ?!").is_empty());
        assert_eq!(split("Wait... * * *"), ["Wait... * * *"]);
    }
}
