//! What a page says about itself: its name, its other names, its opening text,
//! and whether it is current, history or a diary.
use super::{plain, terms};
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
    /// Share of its score a page keeps, unless the search asks for the past.
    pub fn percent(self) -> usize {
        match self {
            Self::Current => 100,
            Self::History => 60,
            Self::Diary => 40,
        }
    }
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

/// File names and titles with one of these words are taken as history.
const HISTORY_NAMES: [&str; 3] = ["history", "archive", "archived"];
/// File names and titles ending in one of these words are taken as a diary, if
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
const LOG: &str = "log.md";
/// First words with which a page's status line says it is no longer current.
const HISTORY_STATUS: [&str; 11] = [
    "historical",
    "history,",
    "history.",
    "history only",
    "this page is history",
    "superseded",
    "archived",
    "obsolete",
    "outdated",
    "out of date",
    "no longer current",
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
    /// Names from "Also called:" lines, normalized.
    pub aliases: Vec<String>,
    pub alias_terms: BTreeSet<String>,
    /// Terms of the opening text and the file name.
    pub opening_terms: BTreeSet<String>,
    pub kind: Kind,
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
            .flat_map(|l| l.split([',', ';']).flat_map(|a| a.split(" / ")))
            .map(|a| plain(a.trim_matches([' ', '"', '“', '”'])))
            .filter(|a| !a.is_empty())
            .collect();
        let kind = opening
            .iter()
            .filter_map(|l| labelled(l, "page kind"))
            .find_map(Kind::from_marker)
            .unwrap_or_else(|| guess_kind(path, &title, &opening, text, raw));
        Self {
            title_terms: terms(&title),
            title,
            alias_terms: aliases.iter().flat_map(|a| terms(a)).collect(),
            aliases,
            opening_terms,
            kind,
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

/// The value of a "Label: value" line. The line may be a list item or a quote,
/// and the label may be bold.
fn labelled<'a>(line: &'a str, label: &str) -> Option<&'a str> {
    let line = line.trim_start_matches([' ', '\t', '>', '-', '*', '_']);
    let (start, rest) = (line.get(..label.len())?, line.get(label.len()..)?);
    if !start.eq_ignore_ascii_case(label) {
        return None;
    }
    let rest = rest.trim_start_matches(['*', '_']).strip_prefix(':')?;
    Some(rest.trim_matches([' ', '\t', '*']))
}

fn guess_kind(path: &str, title: &str, opening: &[&str], text: &str, raw: bool) -> Kind {
    let words = |s: &str| -> Vec<String> {
        s.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty() && !w.bytes().all(|b| b.is_ascii_digit()))
            .map(str::to_string)
            .collect()
    };
    let names = [
        words(path.strip_suffix(".md").unwrap_or(path)),
        words(title),
    ];
    let named_diary = names
        .iter()
        .any(|n| n.last().is_some_and(|w| DIARY_NAMES.contains(&w.as_str())));
    if path == LOG || (named_diary && has_mostly_dated_headings(text)) {
        return Kind::Diary;
    }
    let named_history = names
        .iter()
        .flatten()
        .any(|w| HISTORY_NAMES.contains(&w.as_str()));
    if raw || named_history || says_it_is_history(opening) {
        return Kind::History;
    }
    Kind::Current
}

/// "**Historical snapshot.** ...", "> Archived source document" or "Status:
/// superseded". Only the first line after the title and "Status" lines count,
/// and only their first words, so a page may mention older records freely.
fn says_it_is_history(opening: &[&str]) -> bool {
    let mut lines = opening
        .iter()
        .filter(|l| !l.trim().is_empty() && !l.starts_with("# "));
    let first = lines.next();
    let statuses = lines.chain(first).filter_map(|l| {
        let own = plain_start(l);
        own.starts_with("status")
            .then(|| own.split_once(": ").map(|(_, rest)| rest.to_string()))
            .flatten()
    });
    first
        .into_iter()
        .map(|l| plain_start(l))
        .chain(statuses)
        .any(|l| HISTORY_STATUS.iter().any(|s| l.starts_with(s)))
}

fn plain_start(line: &str) -> String {
    let start: String = line
        .chars()
        .filter(|c| !"*_>`".contains(*c))
        .take(200)
        .collect();
    start.trim_start().to_lowercase()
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
