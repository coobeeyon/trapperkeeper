//! How a text is split into search terms.
//!
//! Saved indexes hold the terms of each page. The bytes of this file are part of
//! what `cache` checks them by, so any edit here makes trk index the pages again.
//! Whatever decides which terms a text has therefore belongs in this file.
use std::collections::BTreeSet;

/// Lowercases text that is about to be searched. Every look at page text goes
/// through here, so that tests can count how much text a search handles.
pub fn lower(s: &str) -> String {
    #[cfg(test)]
    super::tests::HANDLED.with(|n| n.set(n.get() + s.len()));
    s.to_lowercase()
}

/// Words too common to search for.
pub const STOP_WORDS: [&str; 54] = [
    "a", "an", "the", "is", "are", "was", "were", "how", "what", "where", "when", "why", "who",
    "do", "does", "did", "i", "we", "you", "to", "of", "for", "in", "on", "and", "or", "it",
    "this", "that", "with", "can", "my", "which", "be", "been", "has", "have", "had", "from", "by",
    "at", "as", "if", "there", "so", "our", "your", "me", "any", "anyone", "many", "much",
    "should", "not",
];

/// Splits lowercase text into runs of letters, digits and `_-./`. The ending of
/// a contraction or possessive is no word: "what's" gives "what", not "s".
pub fn tokens(lowercase: &str) -> impl Iterator<Item = &str> {
    const APOSTROPHES: [char; 2] = ['\'', '’'];
    lowercase
        .split(|c: char| !(c.is_alphanumeric() || "_-./".contains(c) || APOSTROPHES.contains(&c)))
        .flat_map(|word| {
            let mut follows_letters = false;
            word.split(APOSTROPHES).map(move |part| {
                let end = part
                    .find(|c: char| !c.is_alphanumeric())
                    .unwrap_or(part.len());
                let is_ending = follows_letters
                    && ["s", "t", "m", "d", "re", "ve", "ll"].contains(&&part[..end]);
                follows_letters = part.ends_with(char::is_alphanumeric);
                if is_ending {
                    &part[end..]
                } else {
                    part
                }
            })
        })
}

/// Calls `f` with every search term in lowercase text, stop words included.
pub fn each_term<'a>(lowercase: &'a str, mut f: impl FnMut(&'a str)) {
    for token in tokens(lowercase) {
        let token = token.trim_matches(['.', '/', '-', '_']);
        let compound = token.contains(['-', '_', '/', '.']);
        let parts = token.split(['-', '_', '/', '.']).filter(|_| compound);
        for t in std::iter::once(token).chain(parts) {
            if t.is_empty() {
                continue;
            }
            // A deliberately small inflection fold, not synonym expansion.
            // Preserve identifiers and endings such as status/business/analysis.
            f(
                if t.len() > 4
                    && t.bytes().all(|c| c.is_ascii_alphabetic())
                    && !["ss", "us", "is"].iter().any(|suffix| t.ends_with(suffix))
                {
                    t.strip_suffix('s').unwrap_or(t)
                } else {
                    t
                },
            );
        }
    }
}

/// The search terms in lowercase text.
pub fn terms_in(lowercase: &str) -> BTreeSet<&str> {
    let mut result = BTreeSet::new();
    each_term(lowercase, |t| {
        if !STOP_WORDS.contains(&t) {
            result.insert(t);
        }
    });
    result
}
