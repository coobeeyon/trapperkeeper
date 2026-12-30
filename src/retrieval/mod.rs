pub mod cache;
pub mod corpus;
mod index;
mod profile;
use corpus::{Corpus, Page};
use index::Index;
use profile::{Kind, Profile};
use serde::Serialize;
use std::cell::LazyCell;
use std::collections::BTreeSet;

pub const RANKER: &str = "lexical-v3";

/// Weights of a term by where it is found, next to PASSAGE_FIELD.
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
/// Weight of a term in the passage, and the same again if it is in a bold label.
const PASSAGE_FIELD: usize = 8;
const MOST_PER_TERM: usize = 2 * PASSAGE_FIELD;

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

/// The lines of a page. `str::lines` would drop a second `\r` before the line end.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split_inclusive('\n')
        .map(|line| line.strip_suffix('\n').unwrap_or(line))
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

/// The search terms in lowercase text.
fn terms_in(lowercase: &str) -> BTreeSet<&str> {
    let mut result = BTreeSet::new();
    each_term(lowercase, |t| {
        if !STOP_WORDS.contains(&t) {
            result.insert(t);
        }
    });
    result
}

pub fn terms(s: &str) -> BTreeSet<String> {
    let lowercase = lower(s);
    let terms = terms_in(&lowercase).into_iter();
    terms.map(str::to_string).collect()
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
    /// Every place of a wanted term in a page, in ascending order, with the
    /// term's position in `weights`.
    fn places_in(&self, index: &Index) -> Vec<(usize, usize)> {
        let mut places: Vec<_> = self
            .terms
            .iter()
            .enumerate()
            .flat_map(|(i, t)| {
                let places = index.places(t).into_iter();
                places.map(move |place| (place as usize, i))
            })
            .collect();
        places.sort_unstable();
        places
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
        } else if !skip && !matches!(c, '*' | '`' | '[' | ']' | '#') {
            out.push(c);
        }
    }
    normalize(&out).trim_matches([' ', '-']).to_string()
}
fn exact(q: &str, s: &str) -> bool {
    q.contains([' ', '-', '_', '/', '.']) && plain(s) == q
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

/// The words of a lowercase text in order, stop words included.
fn words(lowercase: &str) -> impl Iterator<Item = &str> {
    tokens(lowercase)
        .flat_map(|t| t.split(|c: char| !c.is_alphanumeric()))
        .filter(|w| !w.is_empty())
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
        let query = lower(query);
        let words: Vec<_> = words(&query).collect();
        Self(
            words
                .windows(2)
                .map(|p| {
                    let weight = (weight(p[0]) + weight(p[1])) / 2;
                    (p[0].to_string(), p[1].to_string(), weight.max(512))
                })
                .collect(),
        )
    }
    /// The score of a text with all of them.
    fn most(&self) -> usize {
        self.0.iter().map(|(_, _, w)| w).sum()
    }
    fn score(&self, text: &str) -> usize {
        let mut found = vec![false; self.0.len()];
        let mut previous = "";
        for word in words(&lower(text)) {
            for ((a, b, _), found) in self.0.iter().zip(&mut found) {
                *found |= b == word && a == previous;
            }
            previous = word;
        }
        let scores = self.0.iter().zip(found).filter(|(_, found)| *found);
        scores.map(|((_, _, weight), _)| weight).sum()
    }
}

/// An excerpt of a section and how well it matches.
struct Passage {
    /// Where it starts and ends in the section.
    start: usize,
    end: usize,
    score: usize,
    /// Characters before the first run of text with a wanted term.
    first_match: usize,
    /// The wanted terms in it, as positions in `Wanted::weights`.
    terms: Vec<usize>,
}

const PASSAGE_CHARS: usize = 600;
const PASSAGE_STEP: usize = 300;

/// The end of the first `n` characters of a text.
fn after_chars(text: &str, n: usize, is_ascii: bool) -> usize {
    if is_ascii {
        n.min(text.len())
    } else {
        text.char_indices().nth(n).map_or(text.len(), |(i, _)| i)
    }
}

/// Finds the best excerpt of a section, given the places of the wanted terms in it.
// Score the bounded text that will actually be returned, not all the words
// scattered through an arbitrarily large section. Overlapping windows also
// reach matches beyond the first 600 characters of a single Markdown line.
fn passage(section: &str, places: &[(usize, usize)], wanted: &Wanted) -> Passage {
    let is_ascii = section.is_ascii();
    // A fixed grid, plus at most one start of a matching line between two of its
    // points. Tiny repeated lines cannot multiply window work.
    let grid: Vec<_> = if is_ascii {
        (0..section.len()).step_by(PASSAGE_STEP).collect()
    } else {
        let starts = section.char_indices().map(|(i, _)| i);
        starts.step_by(PASSAGE_STEP).collect()
    };
    let mut starts = grid.clone();
    let (mut line, mut seen, mut last_step) = (0, 0, None);
    for (place, _) in places {
        // Several places in one line add nothing.
        let newline = section[seen..*place].rfind('\n');
        if newline.is_none() && seen > 0 {
            continue;
        }
        line = newline.map_or(line, |i| seen + i + 1);
        seen = *place;
        let step = grid.partition_point(|g| *g <= line);
        if last_step != Some(step) {
            starts.push(line);
            last_step = Some(step);
        }
    }
    starts.sort_unstable();
    starts.dedup();

    let mut best: Option<Passage> = None;
    // The places in the current window are places[first..next]. Both ends of the
    // windows only move forward.
    let (mut first, mut next) = (0, 0);
    let mut count = vec![0usize; wanted.weights.len()];
    let mut visible_weight = 0;
    for mut start in starts {
        let mut end = start + after_chars(&section[start..], PASSAGE_CHARS, is_ascii);
        // Never create a match by slicing through a larger token. Whitespace
        // boundaries also preserve UTF-8 and keep citations on original lines.
        if !section[..start].ends_with(char::is_whitespace) && start > 0 {
            let window = &section[start..end];
            start += window.find(char::is_whitespace).unwrap_or(window.len());
        }
        if end < section.len() && !section[end..].starts_with(char::is_whitespace) {
            let window = &section[start..end];
            end = start + window.trim_end_matches(|c: char| !c.is_whitespace()).len();
        }
        end = start + section[start..end].trim_end().len();
        start = end - section[start..end].trim_start().len();
        if start == end {
            continue;
        }
        while next < places.len() && places[next].0 < end {
            let term = places[next].1;
            if count[term] == 0 {
                visible_weight += wanted.weights[term].1;
            }
            count[term] += 1;
            next += 1;
        }
        while first < next && places[first].0 < start {
            let term = places[first].1;
            count[term] -= 1;
            if count[term] == 0 {
                visible_weight -= wanted.weights[term].1;
            }
            first += 1;
        }
        // Words in labels count twice, others once. Do not look at the text if
        // even that would not be enough.
        if best
            .as_ref()
            .is_some_and(|b| visible_weight == 0 || MOST_PER_TERM * visible_weight < b.score)
        {
            continue;
        }
        let window = &section[start..end];
        // Wiki entity records commonly use a leading bold label in a bullet
        // instead of a Markdown heading. Only labels visible in this window
        // receive the same local-topic boost; repetition never adds points.
        let labels: BTreeSet<_> = window
            .lines()
            .filter_map(|line| {
                let line = line.trim_start().trim_start_matches("- ");
                line.strip_prefix("**")?.split_once("**").map(|p| p.0)
            })
            .flat_map(|label| wanted.found_in(label))
            .collect();
        let label_weight: usize = wanted
            .weights
            .iter()
            .filter(|(t, _)| labels.contains(t))
            .map(|(_, w)| w)
            .sum();
        let score = PASSAGE_FIELD * (visible_weight + label_weight);
        let first_match = places[first..next]
            .first()
            .and_then(|(place, _)| window.get(..place - start))
            .map_or(0, |before| before.chars().count());
        if best.as_ref().is_none_or(|b| {
            score > b.score || (score > 0 && score == b.score && first_match < b.first_match)
        }) {
            best = Some(Passage {
                start,
                end,
                score,
                first_match,
                terms: (0..count.len()).filter(|t| count[*t] > 0).collect(),
            });
        }
    }
    best.unwrap_or(Passage {
        start: 0,
        end: 0,
        score: 0,
        first_match: 0,
        terms: vec![],
    })
}

/// The matching pages, best first, and warnings about the pages themselves.
/// `indexes` holds the index of each page's text.
pub fn rank(corpus: &Corpus, indexes: &[Index], query: &str) -> (Vec<Hit>, Vec<String>) {
    let query = normalize(query);
    let mut wanted = Wanted {
        terms: terms(&query),
        weights: vec![],
    };
    let places: Vec<_> = indexes.iter().map(|i| wanted.places_in(i)).collect();
    // The terms in each entry for a page in index.md and toc.md.
    let nav_terms: Vec<Vec<_>> = corpus
        .pages
        .iter()
        .map(|p| p.nav.iter().map(|n| wanted.found_in(&n.text)).collect())
        .collect();
    // For each page, whether it has each of the terms, wherever that may be.
    let page_terms: Vec<_> = corpus
        .pages
        .iter()
        .zip(&places)
        .zip(&nav_terms)
        .map(|((p, places), nav_terms)| {
            let mut found = wanted.found_in(&p.path);
            found.extend(nav_terms.iter().flatten().cloned());
            let mut has: Vec<_> = wanted.terms.iter().map(|t| found.contains(t)).collect();
            for (_, term) in places {
                has[*term] = true;
            }
            has
        })
        .collect();
    wanted.weights = wanted
        .terms
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let frequency = page_terms.iter().filter(|has| has[i]).count();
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
        .zip(places.iter().zip(&nav_terms))
        .filter(|(((_, has), _), _)| has.contains(&true))
        .filter_map(|(((page, _), profile), found)| {
            rank_page(page, found, profile, &query, &wanted, &phrases, past)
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
fn context(text: &str) -> String {
    const KEYS: [&str; 7] = [
        "status",
        "verified",
        "supersed",
        "historical",
        "updated",
        "current",
        "date",
    ];
    let context: Vec<_> = lines(text)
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
    (places, nav_terms): (&Vec<(usize, usize)>, &Vec<BTreeSet<String>>),
    profile: &Profile,
    query: &str,
    wanted: &Wanted,
    phrases: &Phrases,
    past: bool,
) -> Option<Hit> {
    let Profile {
        title,
        title_terms,
        aliases,
        alias_terms,
        opening_terms,
        kind,
        ..
    } = profile;
    // Line number and byte offset of the start of each section.
    let mut starts = vec![(0, 0)];
    let (mut line_count, mut offset) = (0, 0);
    for line in lines(&page.text) {
        if line_count > 0 && line.starts_with('#') && line.trim_start_matches('#').starts_with(' ')
        {
            starts.push((line_count, offset));
        }
        line_count += 1;
        offset += line.len() + 1;
    }
    starts.push((line_count, page.text.len()));
    // The best entry of each file counts by itself, so that an entry in toc.md
    // never takes away what index.md says about the page.
    let best_entry = |file: &str| {
        page.nav
            .iter()
            .zip(nav_terms)
            .filter(|(n, _)| n.file == file)
            .map(|(n, found)| (n, alias_exact(query, &n.text), found))
            .max_by_key(|(n, exact, found)| (*exact, found.len(), usize::MAX - n.preference))
    };
    let entries = [best_entry("index.md"), best_entry("toc.md")];
    let entry_terms = |i: usize| entries[i].map(|(_, _, found)| found);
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
    let percent = match kind {
        _ if past => 100,
        Kind::Current => 100,
        Kind::History => HISTORY_PERCENT,
        Kind::Diary => DIARY_PERCENT,
    };
    // The best section so far: how it ranks, its first line, text and heading, the
    // excerpt, and the matched terms.
    let mut best: Option<(_, _, _, _, Passage, _)> = None;
    for bounds in starts.windows(2) {
        let ((start, from), (end, to)) = (bounds[0], bounds[1]);
        if start == end {
            continue;
        }
        let section = &page.text[from..to];
        let section = section.strip_suffix('\n').unwrap_or(section);
        let first_line = lines(section).next().unwrap_or("");
        let heading = first_line
            .strip_prefix('#')
            .map(|_| first_line.trim_start_matches('#').trim())
            .unwrap_or(title);
        let place = |offset| places.partition_point(|(place, _)| *place < offset);
        let places: Vec<_> = places[place(from)..place(to)]
            .iter()
            .map(|(place, term)| (place - from, *term))
            .collect();
        // Which terms are in the heading. Without a heading line it is the title.
        let mut in_heading = vec![false; wanted.weights.len()];
        if first_line.starts_with('#') {
            let in_line = places.iter().take_while(|(at, _)| *at < first_line.len());
            in_line.for_each(|(_, term)| in_heading[*term] = true);
        } else {
            let terms = wanted.weights.iter().zip(&mut in_heading);
            terms.for_each(|((term, _), found)| *found = title_terms.contains(term));
        }
        // Pages have many headings, and few of them matter to a search.
        let header_field = LazyCell::new(|| {
            HEADING_FIELD * HEADING_TERMS / terms_in(&lower(heading)).len().max(HEADING_TERMS)
        });
        // Do not count the title twice where it is also the heading.
        let title_field = if heading == title { 0 } else { TITLE_FIELD };
        // How much each term counts for being in the names of section and page.
        let fields: Vec<_> = wanted
            .weights
            .iter()
            .enumerate()
            .map(|(i, (term, _))| {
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
                let header = if in_heading[i] { *header_field } else { 0 };
                header + title_field * usize::from(title_terms.contains(term)) + about_page
            })
            .collect();
        if places.is_empty() && fields.iter().all(|field| *field == 0) {
            continue;
        }
        let exact_match = page_exact || exact(query, heading);
        let anchored =
            nav_exact && nav.and_then(|n| n.anchor.as_deref()) == Some(anchor(heading).as_str());
        let matched = |visible: &[usize]| -> Vec<usize> {
            let all = 0..fields.len();
            all.filter(|i| fields[*i] > 0 || visible.contains(i))
                .collect()
        };
        // What sections are compared by, given the terms visible in the excerpt
        // and the scores of the excerpt and of phrases.
        let rank = |visible: &[usize], excerpt: usize, phrases: usize| {
            let names = wanted.weights.iter().zip(&fields);
            let names: usize = names.map(|((_, weight), field)| weight * field).sum();
            (
                anchored,
                exact_match,
                !visible.is_empty(),
                (names + excerpt + phrases) * percent / 100,
                matched(visible).len(),
            )
        };
        // Only a section that ranks higher than the best one so far replaces it.
        // Most cannot, even with all their terms in one label and every phrase.
        // Then there is no need to look for the best excerpt.
        let mut all: Vec<_> = places.iter().map(|(_, term)| *term).collect();
        all.sort_unstable();
        all.dedup();
        let most = MOST_PER_TERM * all.iter().map(|i| wanted.weights[*i].1).sum::<usize>();
        let most = rank(&all, most, (PHRASE_HEADING + PHRASE_BODY) * phrases.most());
        if best.as_ref().is_some_and(|(best, ..)| most <= *best) {
            continue;
        }
        let snippet = passage(section, &places, wanted);
        let matched = matched(&snippet.terms);
        if matched.is_empty() {
            continue;
        }
        let excerpt = &section[snippet.start..snippet.end];
        let heading_phrases = match phrases.score(heading) {
            0 => 0,
            phrases => PHRASE_HEADING * phrases * *header_field / HEADING_FIELD,
        };
        let phrases = heading_phrases + PHRASE_BODY * phrases.score(excerpt);
        let rank = rank(&snippet.terms, snippet.score, phrases);
        if best.as_ref().is_none_or(|(best, ..)| rank > *best) {
            best = Some((rank, start, section, heading, snippet, matched));
        }
    }
    let (rank, start, section, heading, snippet, matched) = best?;
    let (_, exact_match, _, score, _) = rank;
    let line_at = |offset| {
        let before: &str = &section[..offset];
        start + 1 + before.bytes().filter(|b| *b == b'\n').count()
    };
    let names = |terms: &[usize]| -> Vec<String> {
        let names = terms.iter().map(|i| wanted.weights[*i].0.clone());
        names.collect()
    };
    Some(Hit {
        path: page.path.clone(),
        title: clip(title, 160),
        heading: clip(heading, 160),
        line_start: line_at(snippet.start),
        line_end: line_at(snippet.end),
        anchor: nav.and_then(|n| n.anchor.clone()),
        digest: page.digest.clone(),
        navigation: nav.map_or(String::new(), |n| format!("{}:{}", n.file, n.line)),
        kind: *kind,
        excerpt_truncated: snippet.start > 0 || snippet.end < section.len(),
        excerpt: section[snippet.start..snippet.end].into(),
        context: context(&page.text),
        partial_match: matched.len() < wanted.terms.len(),
        matched_terms: names(&matched),
        passage_terms: names(&snippet.terms),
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
    })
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
            let indexes = cache::indexes(None, &corpus.pages);
            assert_eq!(rank(&corpus, &indexes, "valve part").0.len(), 1);
            let handled = HANDLED.with(Cell::get);
            assert!(
                handled <= 20 * bytes,
                "{name}: {handled} bytes handled for a {bytes}-byte page"
            );
        }
    }
}
