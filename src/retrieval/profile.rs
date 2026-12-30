//! What a page says about itself: its name, its other names, its opening text,
//! and whether it is current, history or a diary.
use super::{looked_at, normalize, terms};
use serde::Serialize;
use std::collections::BTreeSet;

/// Text before the first subheading counts as the opening, up to this much.
const OPENING_CHARS: usize = 2000;

/// How far a page can be taken as describing the present.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Current,
    /// An older record: superseded, archived or raw source material.
    History,
    /// A running log of dated entries.
    Diary,
}

impl Kind {
    /// The value of a "Page kind:" line, or None if it is not one of the three.
    fn from_marker(value: &str) -> Option<Self> {
        let word = value
            .split(|c: char| !c.is_alphanumeric())
            .find(|w| !w.is_empty())?;
        match word.to_lowercase().as_str() {
            "current" => Some(Self::Current),
            "history" => Some(Self::History),
            "diary" => Some(Self::Diary),
            _ => None,
        }
    }
}

// The guesses below lean towards "current": hiding a current page behind others
// does more harm than showing an old one.

/// Pages are taken as history if their file name ends in one of these words, or
/// a folder they are in is called one of them.
const HISTORY_NAMES: [&str; 3] = ["history", "archive", "archived"];
/// Pages whose file name or title ends in one of these words are a diary, if
/// most of the page's headings are dated as well.
const DIARY_NAMES: [&str; 7] = [
    "log",
    "worklog",
    "devlog",
    "changelog",
    "ledger",
    "journal",
    "diary",
];
/// trk's own diary, whatever its headings look like.
pub const LOG: &str = "log.md";
/// What a status statement says of a page that is no longer current.
const HISTORY_STATUS: [&str; 8] = [
    "historical",
    "history only",
    "superseded",
    "archived",
    "obsolete",
    "outdated",
    "out of date",
    "no longer current",
];
/// What such a statement may call the page, as in "Historical snapshot".
const PAGE_NOUNS: [&str; 10] = [
    "snapshot", "page", "document", "record", "note", "notes", "draft", "copy", "version", "plan",
];
/// A search using one of these words asks about the past.
const PAST_WORDS: [&str; 13] = [
    "history",
    "historical",
    "archive",
    "archived",
    "old",
    "older",
    "past",
    "previous",
    "previously",
    "original",
    "originally",
    "earlier",
    "formerly",
];

pub fn asks_about_the_past(query: &BTreeSet<String>) -> bool {
    PAST_WORDS.iter().any(|w| query.contains(*w))
}

pub struct Profile {
    pub title: String,
    pub title_terms: BTreeSet<String>,
    /// Names from "Also called:" lines, literal but for case and spacing.
    pub aliases: Vec<String>,
    pub alias_terms: BTreeSet<String>,
    /// Terms of the opening text and the file name.
    pub opening_terms: BTreeSet<String>,
    pub kind: Kind,
    /// A "Page kind:" line has a value other than the three kinds.
    pub unknown_kind: bool,
}

impl Profile {
    pub fn new(path: &str, text: &str, raw: bool) -> Self {
        let title = text
            .lines()
            .find_map(|l| l.strip_prefix("# "))
            .unwrap_or(path)
            .to_string();
        let opening = opening(text);
        let name = path.strip_suffix(".md").unwrap_or(path);
        let mut opening_terms = BTreeSet::new();
        let mut chars = 0;
        for line in &opening {
            if chars >= OPENING_CHARS {
                break;
            }
            chars += line.chars().count();
            opening_terms.extend(terms(line));
        }
        opening_terms.extend(terms(name));
        let aliases: Vec<_> = opening
            .iter()
            .filter_map(|l| labelled(l, "also called"))
            .flat_map(names)
            .map(|name| normalize(&name))
            .collect();
        let marker = opening.iter().find_map(|l| labelled(l, "page kind"));
        let marked = marker.map(Kind::from_marker);
        let kind = match marked {
            Some(kind) => kind.unwrap_or(Kind::Current),
            None => guess_kind(path, &title, &opening, text, raw),
        };
        Self {
            title_terms: terms(&title),
            title,
            alias_terms: aliases.iter().flat_map(|a| terms(a)).collect(),
            aliases,
            opening_terms,
            kind,
            unknown_kind: marked == Some(None),
        }
    }
}

/// Lines before the first heading after the title, without fenced code.
fn opening(text: &str) -> Vec<&str> {
    let mut lines = vec![];
    let mut titled = false;
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let is_title = !titled && line.starts_with("# ");
        if !is_title && line.starts_with('#') && line.trim_start_matches('#').starts_with(' ') {
            break;
        }
        titled |= is_title;
        lines.push(line);
    }
    lines
}

/// The value of a "Label: value" line. The line may be a list item, a quote or
/// in backticks, and the label may be bold.
fn labelled<'a>(line: &'a str, label: &str) -> Option<&'a str> {
    let line = line.trim_start_matches([' ', '\t', '>', '-', '*', '_']);
    let line = line
        .strip_prefix('`')
        .and_then(|l| l.trim_end().strip_suffix('`'))
        .unwrap_or(line);
    let (start, rest) = (line.get(..label.len())?, line.get(label.len()..)?);
    if !start.eq_ignore_ascii_case(label) {
        return None;
    }
    let rest = rest.trim_start_matches(['*', '_', ' ']).strip_prefix(':')?;
    let rest = rest
        .strip_prefix("**")
        .or(rest.strip_prefix('*'))
        .unwrap_or(rest);
    Some(rest.trim())
}

/// A quoted name longer than this many characters is not looked for.
const QUOTED_CHARS: usize = 500;

/// Splits a list of names at commas, semicolons and " / ". A name in quotes or
/// backticks may contain those; a quote mark elsewhere is part of the name.
/// Every step looks only a bounded distance past the name it returns.
fn names(list: &str) -> Vec<String> {
    const QUOTES: [(char, char); 3] = [('"', '"'), ('“', '”'), ('`', '`')];
    let mut found = vec![];
    let mut rest = list.trim();
    while !rest.is_empty() {
        let quoted = QUOTES.iter().find_map(|(open, close)| {
            let inner = rest.strip_prefix(*open)?;
            // The closing mark is the first one with a separator or the end after it.
            looked_at(inner.char_indices())
                .take(QUOTED_CHARS)
                .filter(|(_, c)| c == close)
                .find_map(|(end, mark)| {
                    let after = &inner[end + mark.len_utf8()..];
                    let after = separator_at(after).or(after.is_empty().then_some(""))?;
                    Some((&inner[..end], after))
                })
        });
        let (name, remaining) = quoted.unwrap_or_else(|| {
            looked_at(rest.char_indices())
                .find_map(|(i, _)| Some((&rest[..i], separator_at(&rest[i..])?)))
                .unwrap_or((rest, ""))
        });
        if !name.trim().is_empty() {
            found.push(name.trim().to_string());
        }
        rest = remaining.trim_start();
    }
    found
}

/// What follows the separator that the text starts with, if it does.
fn separator_at(s: &str) -> Option<&str> {
    [",", ";", " / ", " ,", " ;"]
        .iter()
        .find_map(|separator| s.strip_prefix(separator))
}

fn guess_kind(path: &str, title: &str, opening: &[&str], text: &str, raw: bool) -> Kind {
    let words = |s: &str| -> Vec<String> {
        s.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty() && !w.bytes().all(|b| b.is_ascii_digit()))
            .map(str::to_string)
            .collect()
    };
    let stem = path.strip_suffix(".md").unwrap_or(path);
    let ends_in = |name: &str, endings: &[&str]| {
        words(name)
            .last()
            .is_some_and(|w| endings.contains(&w.as_str()))
    };
    let named_diary = ends_in(stem, &DIARY_NAMES) || ends_in(title, &DIARY_NAMES);
    if path == LOG || (named_diary && has_mostly_dated_headings(text)) {
        return Kind::Diary;
    }
    let mut folders = stem.split('/').rev().skip(1);
    let named_history = ends_in(stem, &HISTORY_NAMES)
        || folders.any(|f| HISTORY_NAMES.contains(&f.to_lowercase().as_str()));
    if raw || named_history || says_it_is_history(opening) {
        return Kind::History;
    }
    Kind::Current
}

/// Whether the first line after the title, or a "Status:" line, is a statement
/// such as "Historical snapshot.", "This page is out of date" or "Superseded by
/// the new plan". "Archived orders are kept" is about something else.
fn says_it_is_history(opening: &[&str]) -> bool {
    let mut lines = opening
        .iter()
        .filter(|l| !l.trim().is_empty() && !l.starts_with("# "))
        .map(|l| statement_text(l));
    let Some(first) = lines.next() else {
        return false;
    };
    is_history_statement(&first)
        || std::iter::once(first)
            .chain(lines)
            .any(|l| status_value(&l).is_some_and(is_history_statement))
}

/// The start of a line in lowercase, without emphasis and quote marks.
fn statement_text(line: &str) -> String {
    let start: String = line
        .chars()
        .filter(|c| !"*_>`".contains(*c))
        .take(200)
        .collect();
    start.trim_start_matches([' ', '-']).to_lowercase()
}

/// What follows "status:" or "status (...):".
fn status_value(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("status")?.trim_start();
    let rest = match rest.strip_prefix('(') {
        Some(note) => note.split_once(')')?.1,
        None => rest,
    };
    rest.strip_prefix(':').map(str::trim_start)
}

fn is_history_statement(line: &str) -> bool {
    // Said outright, so that "history:" cannot be a label for something else.
    if let Some(rest) = line.strip_prefix("this page is history") {
        return !rest.starts_with(char::is_alphanumeric) && !rest.starts_with(' ');
    }
    let line = line.strip_prefix("this page is ").unwrap_or(line);
    let end = [". ", "; ", " - ", " – ", " — ", " ("]
        .iter()
        .filter_map(|mark| line.find(mark))
        .min()
        .unwrap_or(line.len());
    let phrase = line[..end].trim_end_matches(['.', ';', '!', ' ']);
    HISTORY_STATUS.iter().any(|status| {
        let Some(rest) = phrase.strip_prefix(status) else {
            return false;
        };
        let words: Vec<_> = rest.split_whitespace().collect();
        rest.is_empty()
            || rest.starts_with(" by ")
            || (rest.starts_with(' ')
                && words.len() <= 3
                && words.last().is_some_and(|w| PAGE_NOUNS.contains(w)))
    })
}

fn has_mostly_dated_headings(text: &str) -> bool {
    let (mut headings, mut dated) = (0, 0);
    for line in text.lines().filter(|l| l.starts_with("##")) {
        headings += 1;
        dated += usize::from(contains_date(line));
    }
    dated * 2 > headings
}

/// Whether the text contains a date such as 2026-01-31.
fn contains_date(s: &str) -> bool {
    s.as_bytes().windows(10).any(|w| {
        w.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            _ => c.is_ascii_digit(),
        })
    })
}
