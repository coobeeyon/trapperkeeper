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
/// Share of its score, in percent, that history keeps unless the search asks
/// about the past.
const HISTORY_PERCENT: usize = 60;
/// The same for a diary, which mentions a little of everything.
const DIARY_PERCENT: usize = 40;
/// Extra weight for neighbouring query words that are neighbours here too.
const PHRASE_HEADING: usize = 4;
const PHRASE_BODY: usize = 2;

/// Lowercases text that is about to be searched. Every look at page text goes
/// through here, so that tests can count how much text a search handles.
fn lower(s: &str) -> String {
    #[cfg(test)]
    tests::HANDLED.with(|n| n.set(n.get() + s.len()));
    s.to_lowercase()
}

/// Passes characters on, counted in tests like the text in `lower`.
fn looked_at<T>(chars: impl Iterator<Item = T>) -> impl Iterator<Item = T> {
    chars.inspect(|_| {
        #[cfg(test)]
        tests::HANDLED.with(|n| n.set(n.get() + 1));
    })
}

pub fn normalize(s: &str) -> String {
    lower(s).split_whitespace().collect::<Vec<_>>().join(" ")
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
    each_term(&lower(s), |t| {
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
        each_term(&lower(text), |t| {
            if self.terms.contains(t) && !found.contains(t) {
                found.insert(t.to_string());
            }
        });
        found
    }
    fn occurs_in(&self, text: &str) -> bool {
        let mut occurs = false;
        each_term(&lower(text), |t| {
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
    /// The index.md or toc.md entry for the page, empty if there is none.
    pub navigation: String,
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
    #[serde(skip)]
    named: Named,
    /// The root log, in a search that does not ask about the past.
    #[serde(skip)]
    last: bool,
}

/// Whether the whole query is a name of the page, from weakest to strongest.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Named {
    No,
    /// An older page that somebody gave this very name, in "Also called:" or
    /// index.md. Its title alone does not count, except for a diary: that is
    /// what people call it by, and no current page replaces it.
    Older,
    /// A current page or one of its sections, or the path of any page.
    Yes,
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
/// Whether the query is one of the names, character for character except for
/// case, spacing and quote marks around the query.
fn is_one_of(query: &str, names: &[String]) -> bool {
    let unquoted = query.trim_matches(['"', '“', '”']);
    names.iter().any(|name| name == query || name == unquoted)
}
fn anchor(heading: &str) -> String {
    lower(heading)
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
    tokens(&lower(s))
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

/// The matching pages, best first, and warnings about the pages themselves.
pub fn rank(corpus: &Corpus, query: &str) -> (Vec<Hit>, Vec<String>) {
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
    let profiles: Vec<_> = corpus
        .pages
        .iter()
        .map(|p| Profile::new(&p.path, &p.text, p.raw))
        .collect();
    let unknown: Vec<_> = corpus
        .pages
        .iter()
        .zip(&profiles)
        .filter(|(_, profile)| profile.unknown_kind)
        .map(|(page, _)| corpus::short_name(&page.path))
        .collect();
    let mut warnings = vec![];
    if !unknown.is_empty() {
        warnings.push(format!(
            "unknown \"Page kind\", taken as current (use current, history or diary): {}",
            corpus::first_few(&unknown)
        ));
    }
    let mut hits: Vec<_> = corpus
        .pages
        .iter()
        .zip(&page_terms)
        .zip(&profiles)
        .filter(|((_, found), _)| !found.is_empty())
        .filter_map(|((page, _), profile)| {
            rank_page(page, profile, &query, &wanted, &phrases, past)
        })
        .collect();
    hits.sort_by(|a, b| {
        b.named
            .cmp(&a.named)
            .then(a.last.cmp(&b.last))
            .then((!b.passage_terms.is_empty()).cmp(&!a.passage_terms.is_empty()))
            .then(b.score.cmp(&a.score))
            .then(b.matched_terms.len().cmp(&a.matched_terms.len()))
            .then(a.preference.cmp(&b.preference))
            .then(a.path.cmp(&b.path))
            .then(a.line_start.cmp(&b.line_start))
    });
    (hits, warnings)
}

/// Lines near the top of a page that date it or tell its status.
fn context(lines: &[&str]) -> String {
    const KEYS: [&str; 7] = [
        "status",
        "verified",
        "supersed",
        "historical",
        "updated",
        "current",
        "date",
    ];
    let context: Vec<_> = lines
        .iter()
        .take(20)
        .enumerate()
        .filter(|(i, line)| {
            let line = lower(line);
            *i == 0 || KEYS.iter().any(|key| line.contains(key))
        })
        .map(|(i, line)| format!("L{}: {}", i + 1, clip(line, 400)))
        .collect();
    clip(&context.join("\n"), 400)
}

fn rank_page(
    page: &Page,
    profile: &Profile,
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
        ..
    } = profile;
    let context = context(&lines);
    let mut starts = vec![0];
    for (i, line) in lines.iter().enumerate().skip(1) {
        if line.starts_with('#') && line.trim_start_matches('#').starts_with(' ') {
            starts.push(i);
        }
    }
    starts.push(lines.len());
    // The best entry of each file counts by itself, so that an entry in toc.md
    // never takes away what index.md says about the page.
    let best_entry = |file: &str| {
        page.nav
            .iter()
            .filter(|n| n.file == file)
            .map(|n| (n, alias_exact(query, &n.text), wanted.found_in(&n.text)))
            .max_by_key(|(n, exact, found)| (*exact, found.len(), usize::MAX - n.preference))
    };
    let entries = [best_entry("index.md"), best_entry("toc.md")];
    let entry_terms = |i: usize| entries[i].as_ref().map(|(_, _, found)| found);
    // The entry to report: one that is an exact match, or else that matches.
    let reported = entries
        .iter()
        .flatten()
        .min_by_key(|(_, exact, found)| (!exact, found.is_empty()));
    let nav = reported.map(|(n, _, _)| *n);
    let nav_exact = reported.is_some_and(|(_, exact, _)| *exact);
    let title_exact = exact(query, title);
    let root_log = *kind == Kind::Diary && page.path == profile::LOG;
    let given_name = nav_exact
        || is_one_of(query, aliases)
        || (title_exact && *kind == Kind::Diary && !root_log);
    let path_exact = exact(query, &page.path);
    let page_exact = given_name || path_exact || title_exact;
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
                (entry_terms(0), NAME_FIELD),
                (entry_terms(1), 1),
                (Some(alias_terms), NAME_FIELD),
                (Some(opening_terms), OPENING_FIELD),
            ]
            .iter()
            .filter(|(terms, _)| terms.is_some_and(|t| t.contains(term)))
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
            let percent = match kind {
                Kind::Current => 100,
                Kind::History => HISTORY_PERCENT,
                Kind::Diary => DIARY_PERCENT,
            };
            score = score * percent / 100;
        }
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
            navigation: nav.map_or(String::new(), |n| format!("{}:{}", n.file, n.line)),
            kind: *kind,
            excerpt_truncated: snippet.truncated,
            excerpt: snippet.text,
            context: context.clone(),
            partial_match: matched.len() < wanted.terms.len(),
            matched_terms: matched,
            passage_terms: snippet.terms.into_iter().collect(),
            exact_match,
            named: if path_exact || (exact_match && (past || *kind == Kind::Current)) {
                Named::Yes
            } else if given_name {
                Named::Older
            } else {
                Named::No
            },
            last: root_log && !past,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        /// Bytes of text lowercased for searching on this thread.
        pub static HANDLED: Cell<usize> = const { Cell::new(0) };
    }

    #[test]
    fn work_grows_with_the_text_not_with_lines_times_sections() {
        let sections = "## Part\nvalve\n".repeat(500);
        for (name, text) in [
            (
                "status",
                format!("# Valve\nStatus: {}\n{sections}", "x".repeat(20_000)),
            ),
            ("title", format!("# {}\n{sections}", "valve ".repeat(4_000))),
            (
                "names",
                format!(
                    "# Valve\nAlso called: {}\n{sections}",
                    "part x, ".repeat(3_000)
                ),
            ),
            (
                "quotes",
                format!(
                    "# Valve\nAlso called: {}\n{sections}",
                    "\"part ".repeat(3_000)
                ),
            ),
            (
                "quoted",
                format!(
                    "# Valve\nAlso called: {}\n{sections}",
                    "\"part\", \"".repeat(3_000)
                ),
            ),
        ] {
            let bytes = text.len();
            let corpus = Corpus {
                pages: vec![Page {
                    path: "pages/valve.md".into(),
                    text,
                    digest: String::new(),
                    nav: vec![],
                    raw: false,
                }],
                warnings: vec![],
                excluded: 0,
                ignored: Default::default(),
                bytes,
                candidates: 1,
                fingerprint: String::new(),
            };
            HANDLED.with(|n| n.set(0));
            assert_eq!(rank(&corpus, "valve part").0.len(), 1);
            let handled = HANDLED.with(Cell::get);
            assert!(
                handled <= 20 * bytes,
                "{name}: {handled} bytes handled for a {bytes}-byte page"
            );
        }
    }
}
