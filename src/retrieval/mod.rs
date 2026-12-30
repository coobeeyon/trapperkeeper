pub mod corpus;
mod profile;
use corpus::{Corpus, Page};
use profile::{Kind, Profile};
use serde::Serialize;
use std::collections::BTreeSet;

pub const RANKER: &str = "lexical-v3";

/// Weights of a term by where it is found, next to 8 for the passage itself.
const HEADING_FIELD: usize = 8;
const TITLE_FIELD: usize = 4;
/// The names people gave a page: its "Also called" line or index.md entry.
const NAME_FIELD: usize = 8;
/// The page's opening text or file name.
const OPENING_FIELD: usize = 2;
/// A heading naming its subject is short. Matches in one longer than this many
/// terms count proportionally less, so a sentence-long log entry cannot win on
/// words it merely mentions.
const HEADING_TERMS: usize = 12;
/// Extra weight for neighbouring query words that are neighbours here too.
const PHRASE_HEADING: usize = 4;
const PHRASE_BODY: usize = 2;

pub fn normalize(s: &str) -> String {
    s.to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Words too common to search for.
const STOP_WORDS: [&str; 54] = [
    "a", "an", "the", "is", "are", "was", "were", "how", "what", "where", "when", "why", "who",
    "do", "does", "did", "i", "we", "you", "to", "of", "for", "in", "on", "and", "or", "it",
    "this", "that", "with", "can", "my", "which", "be", "been", "has", "have", "had", "from", "by",
    "at", "as", "if", "there", "so", "our", "your", "me", "any", "anyone", "many", "much",
    "should", "not",
];

/// Splits lowercase text into runs of letters, digits and `_-./`. The ending of
/// a contraction or possessive is no word: "what's" gives "what", not "s".
fn tokens(lowercase: &str) -> impl Iterator<Item = &str> {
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
fn each_term<'a>(lowercase: &'a str, mut f: impl FnMut(&'a str)) {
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

pub fn terms(s: &str) -> BTreeSet<String> {
    let mut result = BTreeSet::new();
    each_term(&s.to_lowercase(), |t| {
        if !STOP_WORDS.contains(&t) && !result.contains(t) {
            result.insert(t.to_string());
        }
    });
    result
}

/// The words being searched for, with their weights.
struct Wanted {
    terms: BTreeSet<String>,
    weights: Vec<(String, usize)>,
}

impl Wanted {
    /// The wanted terms in a text. Much cheaper than collecting all its terms.
    fn found_in(&self, text: &str) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        each_term(&text.to_lowercase(), |t| {
            if self.terms.contains(t) && !found.contains(t) {
                found.insert(t.to_string());
            }
        });
        found
    }
    fn occurs_in(&self, text: &str) -> bool {
        let mut occurs = false;
        each_term(&text.to_lowercase(), |t| {
            occurs = occurs || self.terms.contains(t);
        });
        occurs
    }
}

#[derive(Clone, Serialize)]
pub struct Hit {
    pub path: String,
    pub title: String,
    pub heading: String,
    pub line_start: usize,
    pub line_end: usize,
    pub anchor: Option<String>,
    pub digest: String,
    /// The index.md or toc.md entry that helped, if any.
    pub navigation: Option<String>,
    pub kind: Kind,
    pub excerpt: String,
    pub context: String,
    pub matched_terms: Vec<String>,
    pub passage_terms: Vec<String>,
    pub partial_match: bool,
    pub exact_match: bool,
    pub score: usize,
    pub excerpt_truncated: bool,
    #[serde(skip)]
    preference: usize,
    #[serde(skip)]
    anchored: bool,
    /// The query is a name of this page, or of a section of a current page.
    #[serde(skip)]
    named: bool,
}

fn plain(s: &str) -> String {
    // Strip link destinations and inline markup from aliases, without evaluating content.
    let mut out = String::new();
    let mut skip = false;
    for c in s.chars() {
        if c == '(' {
            skip = true;
        } else if c == ')' {
            skip = false;
        } else if !skip && !"*`[]#".contains(c) {
            out.push(c);
        }
    }
    normalize(&out).trim_matches([' ', '-']).to_string()
}
fn exact(q: &str, s: &str) -> bool {
    let p = plain(s);
    p == q && (q.contains(' ') || q.contains(['-', '_', '/', '.']))
}
fn alias_exact(query: &str, text: &str) -> bool {
    let aliases = text
        .split_once("**")
        .and_then(|(_, rest)| rest.split_once("**"))
        .map_or(text, |(aliases, _)| aliases);
    aliases.split(" / ").any(|alias| exact(query, alias))
}
fn anchor(heading: &str) -> String {
    heading
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace() || *c == '-' || *c == '_')
        .map(|c| if c.is_whitespace() { '-' } else { c })
        .collect()
}
fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// The words of a text in order, stop words included.
fn words(s: &str) -> Vec<String> {
    tokens(&s.to_lowercase())
        .flat_map(|t| t.split(|c: char| !c.is_alphanumeric()))
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// Pairs of neighbouring query words, such as "new orleans" or "to do".
struct Phrases(Vec<(String, String, usize)>);

impl Phrases {
    fn new(query: &str, wanted: &Wanted) -> Self {
        let weight = |w: &str| {
            wanted
                .found_in(w)
                .iter()
                .filter_map(|t| wanted.weights.iter().find(|(x, _)| x == t))
                .map(|(_, w)| *w)
                .max()
                .unwrap_or(0)
        };
        let words = words(query);
        Self(
            words
                .windows(2)
                .map(|p| {
                    let weight = (weight(&p[0]) + weight(&p[1])) / 2;
                    (p[0].clone(), p[1].clone(), weight.max(512))
                })
                .collect(),
        )
    }
    fn score(&self, text: &str) -> usize {
        let words = words(text);
        let pairs: BTreeSet<_> = words.windows(2).map(|p| (&*p[0], &*p[1])).collect();
        self.0
            .iter()
            .filter(|(a, b, _)| pairs.contains(&(a.as_str(), b.as_str())))
            .map(|(_, _, w)| w)
            .sum()
    }
}

struct Passage {
    text: String,
    terms: BTreeSet<String>,
    score: usize,
    first_match: usize,
    start: usize,
    end: usize,
    truncated: bool,
}

// Score the bounded text that will actually be returned, not all the words
// scattered through an arbitrarily large section. Overlapping windows also
// reach matches beyond the first 600 characters of a single Markdown line.
fn passage(lines: &[&str], wanted: &Wanted) -> Passage {
    let mut chars = Vec::new();
    let mut line_at = Vec::new();
    let mut starts = BTreeSet::from([0]);
    let mut matched_buckets = BTreeSet::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            chars.push('\n');
            line_at.push(i - 1);
        }
        // At most one matching line start per 300-character bucket, plus the
        // fixed grid below. Tiny repeated lines cannot multiply window work.
        let bucket = chars.len() / 300;
        if !matched_buckets.contains(&bucket) && wanted.occurs_in(line) {
            starts.insert(chars.len());
            matched_buckets.insert(bucket);
        }
        for c in line.chars() {
            chars.push(c);
            line_at.push(i);
        }
    }
    starts.extend((0..chars.len()).step_by(300));
    let mut best: Option<Passage> = None;
    for mut start in starts {
        let mut end = (start + 600).min(chars.len());
        // Never create a match by slicing through a larger token. Whitespace
        // boundaries also preserve UTF-8 and keep citations on original lines.
        if start > 0 && !chars[start - 1].is_whitespace() {
            while start < end && !chars[start].is_whitespace() {
                start += 1;
            }
        }
        if end < chars.len() && !chars[end].is_whitespace() {
            while end > start && !chars[end - 1].is_whitespace() {
                end -= 1;
            }
        }
        while start < end && chars[start].is_whitespace() {
            start += 1;
        }
        while end > start && chars[end - 1].is_whitespace() {
            end -= 1;
        }
        if start == end {
            continue;
        }
        let text: String = chars[start..end].iter().collect();
        let visible = wanted.found_in(&text);
        // Wiki entity records commonly use a leading bold label in a bullet
        // instead of a Markdown heading. Only labels visible in this window
        // receive the same local-topic boost; repetition never adds points.
        let labels: BTreeSet<_> = text
            .lines()
            .filter_map(|line| {
                let line = line.trim_start().trim_start_matches("- ");
                line.strip_prefix("**")?.split_once("**").map(|p| p.0)
            })
            .flat_map(|label| wanted.found_in(label))
            .collect();
        let score = wanted
            .weights
            .iter()
            .map(|(t, w)| {
                w * (8 * usize::from(visible.contains(t)) + 8 * usize::from(labels.contains(t)))
            })
            .sum();
        if best.as_ref().is_some_and(|b| score < b.score) {
            continue;
        }
        let mut first_match = 0;
        for word in text.split_inclusive(char::is_whitespace) {
            if wanted.occurs_in(word) {
                break;
            }
            first_match += word.chars().count();
        }
        if best.as_ref().is_none_or(|b| {
            score > b.score || (score > 0 && score == b.score && first_match < b.first_match)
        }) {
            best = Some(Passage {
                text,
                terms: visible,
                score,
                first_match,
                start: line_at[start],
                end: line_at[end - 1],
                truncated: start > 0 || end < chars.len(),
            });
        }
    }
    best.unwrap_or(Passage {
        text: String::new(),
        terms: BTreeSet::new(),
        score: 0,
        first_match: 0,
        start: 0,
        end: 0,
        truncated: !chars.is_empty(),
    })
}

pub fn rank(corpus: &Corpus, query: &str) -> Vec<Hit> {
    let query = normalize(query);
    let mut wanted = Wanted {
        terms: terms(&query),
        weights: vec![],
    };
    let page_terms: Vec<_> = corpus
        .pages
        .iter()
        .map(|p| {
            let mut found = wanted.found_in(&p.text);
            found.extend(wanted.found_in(&p.path));
            for nav in &p.nav {
                found.extend(wanted.found_in(&nav.text));
            }
            found
        })
        .collect();
    wanted.weights = wanted
        .terms
        .iter()
        .map(|t| {
            let frequency = page_terms.iter().filter(|set| set.contains(t)).count();
            // Logarithmic rarity: one unusual incidental word must not drown
            // out several common words that jointly describe the question.
            let rarity = ((corpus.pages.len() + 1) as f64 / (frequency + 1) as f64).ln();
            (t.clone(), 1024 + (1024.0 * rarity).round() as usize)
        })
        .collect();
    let phrases = Phrases::new(&query, &wanted);
    let past = profile::asks_about_the_past(&wanted.terms);
    let mut hits: Vec<_> = corpus
        .pages
        .iter()
        .zip(&page_terms)
        .filter(|(_, found)| !found.is_empty())
        .filter_map(|(page, _)| rank_page(page, &query, &wanted, &phrases, past))
        .collect();
    hits.sort_by(|a, b| {
        b.named
            .cmp(&a.named)
            .then((!b.passage_terms.is_empty()).cmp(&!a.passage_terms.is_empty()))
            .then(b.score.cmp(&a.score))
            .then(b.matched_terms.len().cmp(&a.matched_terms.len()))
            .then(a.preference.cmp(&b.preference))
            .then(a.path.cmp(&b.path))
            .then(a.line_start.cmp(&b.line_start))
    });
    hits
}

fn rank_page(
    page: &Page,
    query: &str,
    wanted: &Wanted,
    phrases: &Phrases,
    past: bool,
) -> Option<Hit> {
    let lines: Vec<_> = page.text.lines().collect();
    let Profile {
        title,
        title_terms,
        aliases,
        alias_terms,
        opening_terms,
        kind,
    } = &Profile::new(&page.path, &page.text, page.raw);
    let mut starts = vec![0];
    for (i, line) in lines.iter().enumerate().skip(1) {
        if line.starts_with('#') && line.trim_start_matches('#').starts_with(' ') {
            starts.push(i);
        }
    }
    starts.push(lines.len());
    let nav = page.nav.iter().max_by_key(|n| {
        (
            alias_exact(query, &n.text),
            wanted.found_in(&n.text).len(),
            usize::MAX - n.preference,
        )
    });
    let nav_terms = &nav.map(|n| wanted.found_in(&n.text)).unwrap_or_default();
    let nav_field = if nav.is_some_and(|n| n.file == "index.md") {
        NAME_FIELD
    } else {
        1
    };
    let nav_exact = nav.is_some_and(|n| alias_exact(query, &n.text));
    let page_exact = nav_exact
        || aliases.iter().any(|alias| exact(query, alias))
        || exact(query, title)
        || exact(query, &page.path);
    let mut best: Option<Hit> = None;
    for section in starts.windows(2) {
        let (start, end) = (section[0], section[1]);
        if start == end {
            continue;
        }
        let heading = lines[start]
            .strip_prefix('#')
            .map(|_| lines[start].trim_start_matches('#').trim())
            .unwrap_or(title);
        let header_terms = terms(heading);
        let snippet = passage(&lines[start..end], wanted);
        let body_terms = &snippet.terms;
        let header_field = HEADING_FIELD * HEADING_TERMS / header_terms.len().max(HEADING_TERMS);
        // Do not count the title twice where it is also the heading.
        let title_field = if heading == title { 0 } else { TITLE_FIELD };
        let mut matched = vec![];
        let mut score = snippet.score;
        for (term, weight) in &wanted.weights {
            // What the section and the page say they are about adds up: a page
            // about the subject beats a stray section that mentions it.
            let about_page = [
                (nav_terms, nav_field),
                (alias_terms, NAME_FIELD),
                (opening_terms, OPENING_FIELD),
            ]
            .iter()
            .filter(|(terms, _)| terms.contains(term))
            .map(|(_, field)| *field)
            .max()
            .unwrap_or(0);
            let field = header_field * usize::from(header_terms.contains(term))
                + title_field * usize::from(title_terms.contains(term))
                + about_page;
            if field > 0 || body_terms.contains(term) {
                matched.push(term.clone());
                score += weight * field;
            }
        }
        if matched.is_empty() {
            continue;
        }
        score += PHRASE_HEADING * phrases.score(heading) * header_field / HEADING_FIELD
            + PHRASE_BODY * phrases.score(&snippet.text);
        if !past {
            score = score * kind.percent() / 100;
        }
        let context = lines
            .iter()
            .take(20)
            .enumerate()
            .filter(|(i, l)| {
                *i == 0
                    || [
                        "status",
                        "verified",
                        "supersed",
                        "historical",
                        "updated",
                        "current",
                        "date",
                    ]
                    .iter()
                    .any(|key| l.to_lowercase().contains(key))
            })
            .map(|(i, l)| format!("L{}: {}", i + 1, l))
            .collect::<Vec<_>>()
            .join("\n");
        let exact_match = page_exact || exact(query, heading);
        let hit = Hit {
            anchored: nav_exact
                && nav.and_then(|n| n.anchor.as_deref()) == Some(anchor(heading).as_str()),
            path: page.path.clone(),
            title: clip(title, 160),
            heading: clip(heading, 160),
            line_start: start + snippet.start + 1,
            line_end: start + snippet.end + 1,
            anchor: nav.and_then(|n| n.anchor.clone()),
            digest: page.digest.clone(),
            navigation: nav.map(|n| format!("{}:{}", n.file, n.line)),
            kind: *kind,
            excerpt_truncated: snippet.truncated,
            excerpt: snippet.text,
            context: clip(&context, 400),
            partial_match: matched.len() < wanted.terms.len(),
            matched_terms: matched,
            passage_terms: snippet.terms.into_iter().collect(),
            exact_match,
            named: page_exact || (exact_match && (past || *kind == Kind::Current)),
            score,
            preference: nav.map_or(usize::MAX, |n| n.preference),
        };
        if best.as_ref().is_none_or(|b| {
            (
                hit.anchored,
                hit.exact_match,
                !hit.passage_terms.is_empty(),
                hit.score,
                hit.matched_terms.len(),
            ) > (
                b.anchored,
                b.exact_match,
                !b.passage_terms.is_empty(),
                b.score,
                b.matched_terms.len(),
            )
        }) {
            best = Some(hit);
        }
    }
    best
}
