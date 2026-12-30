//! Search by meaning, and how it is put together with the search by words.
//!
//! The settings come from a trial of real searches with bge-small-en-v1.5. Another
//! model gives other similarities, so they would have to be measured again.
use super::{
    clip, context, corpus::Corpus, corpus::Page, index::Index, lines, normalize, passage, profile,
    store::Blocked, terms, Hit, Named, Profile, Wanted,
};
use super::{
    model::{Files, Stat},
    vectors::{locate, Builder, Count, Limits, Near, Vectors},
};
use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant};

pub const RANKER: &str = "lexical-v3+meaning-v1";

/// Share of meaning in a page's score; the rest is words.
const MEANING: f64 = 0.5;
/// The score for meaning falls from 1 for the nearest page to 0 for the one that
/// comes this many places after it.
const DEPTH: usize = 100;
/// These two are never farther apart than this. In a small wiki, or for a search
/// that is about nothing in it, all pages are equally near and it means little.
const LEAST_SPREAD: f64 = 0.06;
/// A page without any word of the search is a result from this similarity on.
/// The nearest page to a search for something else comes close to it.
const NEAR_ENOUGH: f32 = 0.68;
/// What an older page loses unless the search asks about the past,
/// in standard deviations of the similarity of all pages.
const OLDER: f64 = 1.0;

/// A search uses meaning if at most this share of the passages, in percent, has
/// no vector yet.
const MOST_MISSING: usize = 10;
/// A search makes up to this many missing vectors itself, and begins none after
/// this time.
const TOP_UP: usize = 64;
const TOP_UP_TIME: Duration = Duration::from_millis(500);
const TOP_UP_THREADS: usize = 4;
/// Vectors no longer needed are kept up to this share, in percent, of the others:
/// a branch that is checked out for a moment must not cost minutes afterwards.
const SPARE: usize = 25;

/// How often `trk prepare` tells how far it is, and saves what it has.
const TELL_EVERY: Duration = Duration::from_secs(10);
const SAVE_EVERY: Duration = Duration::from_secs(30);

/// How long it waits for another one to finish.
const WAIT: Duration = Duration::from_secs(3);

/// What is near to a search in meaning.
pub struct Found {
    /// For each page its nearest passage.
    near: Vec<Option<Near>>,
    pub count: Count,
}

impl Count {
    fn is_enough(&self) -> bool {
        self.missing * 100 <= self.all * MOST_MISSING
    }
}

/// Finds the passages nearest to a query. `git_dir` is where vectors are saved;
/// nothing is written there unless `save`. An error says why there is no search
/// by meaning.
pub fn search(
    model: &Path,
    git_dir: Option<&Path>,
    save: bool,
    pages: &[Page],
    query: &str,
) -> Result<Found, String> {
    let read = || git_dir.map(Vectors::read).unwrap_or_default();
    let saved = read();
    let files = Files::open(model, saved.known)?;
    let moved = files.known.stat != Stat::default() && files.known != saved.known;
    let mut vectors = saved.only_from(&files);
    let sections = locate(pages);
    let mut count = vectors.count(&sections);
    // One search at a time adds what is missing, if that is enough to be of use.
    // The others do with what there is.
    let after = Count {
        missing: count.missing.saturating_sub(TOP_UP),
        ..count
    };
    let builder = git_dir
        .filter(|_| save && after.is_enough() && (count.missing > 0 || moved))
        .and_then(|git_dir| Builder::start(git_dir).ok());
    if builder.is_none() && !count.is_enough() {
        return Err(not_ready(git_dir, count));
    }
    let model = files.load(files.tokenizer()?)?;
    if let Some(builder) = builder {
        // Another search may have added them since.
        vectors = read().only_from(&files);
        let limits = Limits {
            threads: TOP_UP_THREADS.min(cores()),
            passages: TOP_UP,
            until: Some(Instant::now() + TOP_UP_TIME),
        };
        let before = vectors.count(&sections);
        if before.missing > 0 {
            vectors.fill(&sections, &model, &limits, |_, _, _| Ok(()))?;
        }
        count = vectors.count(&sections);
        if before.missing > 0 || moved {
            builder.save(&mut vectors, &sections, SPARE);
        }
    }
    if !count.is_enough() {
        return Err(not_ready(git_dir, count));
    }
    let query = model.runner().query(query)?;
    Ok(Found {
        near: vectors.nearest(pages.len(), &sections, &query),
        count,
    })
}

/// Makes all missing vectors and drops those that are not needed. Says what it did.
pub fn prepare(
    model: &Path,
    git_dir: &Path,
    pages: &[Page],
    threads: usize,
) -> Result<String, String> {
    let start = Instant::now();
    let builder = loop {
        match Builder::start(git_dir) {
            // Perhaps only a search that adds a few.
            Err(Blocked::Busy) if start.elapsed() < WAIT => std::thread::sleep(WAIT / 50),
            result => break result,
        }
    };
    let builder = match builder {
        Ok(builder) => builder,
        Err(Blocked::Busy) => {
            return Ok("Another trk is adding vectors to this wiki. Nothing done.".into())
        }
        Err(Blocked::NoPlace) => {
            return Err(format!("cannot save vectors in {}", git_dir.display()));
        }
    };
    let saved = Vectors::read(git_dir);
    let files = Files::open(model, saved.known)?;
    let mut vectors = saved.only_from(&files);
    let sections = locate(pages);
    let model = files.load(files.tokenizer()?)?;
    let limits = Limits {
        threads,
        passages: usize::MAX,
        until: None,
    };
    let start = Instant::now();
    let (mut told, mut saved, mut made) = (start, start, 0);
    vectors.fill(&sections, &model, &limits, |vectors, done, all| {
        made = done;
        if done == 1 && !vectors.has_room_for(all) {
            return Err(format!("{all} passages are more than trk can save"));
        }
        if told.elapsed() >= TELL_EVERY {
            told = Instant::now();
            let left = start.elapsed().as_secs_f64() * (all - done) as f64 / done as f64;
            eprintln!("{done} of {all} passages, about {:.0} s left", left);
        }
        // So that little is lost if this is stopped.
        if saved.elapsed() >= SAVE_EVERY {
            saved = Instant::now();
            let _ = builder.write(vectors);
        }
        Ok(())
    })?;
    builder
        .save(&mut vectors, &sections, 0)
        .ok_or_else(|| format!("cannot save vectors in {}", git_dir.display()))?;
    let count = vectors.count(&sections);
    Ok(format!(
        "All {} passages have a vector, {made} of them new ({:.0} s).",
        count.all,
        start.elapsed().as_secs_f64()
    ))
}

pub fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

fn not_ready(git_dir: Option<&Path>, count: Count) -> String {
    let what = match git_dir.is_some_and(Builder::is_at_work) {
        true => "another trk is making them now",
        false => "`trk prepare` makes them",
    };
    format!(
        "{} of about {} passages have no vector yet; {what}",
        count.missing, count.all
    )
}

/// Ranks the pages by words and meaning. `hits` are the pages found by words,
/// best first, and `profiles` belong to the pages.
pub fn combine(
    corpus: &Corpus,
    profiles: &[Profile],
    hits: Vec<Hit>,
    found: Found,
    query: &str,
) -> Vec<Hit> {
    let whole = normalize(query);
    let whole = whole.trim_matches(['"', '“', '”', '`']);
    let terms = terms(whole);
    let past = profile::asks_about_the_past(&terms);
    let weights = terms.iter().map(|t| (t.clone(), 1)).collect();
    let wanted = Wanted { terms, weights };

    let near: Vec<_> = found
        .near
        .iter()
        .map(|near| near.as_ref().map(|near| f64::from(near.similarity)))
        .collect();
    let known = || near.iter().flatten();
    let number = known().count().max(1) as f64;
    let mean = known().sum::<f64>() / number;
    let deviation = (known().map(|x| (x - mean).powi(2)).sum::<f64>() / number).sqrt();
    let near: Vec<_> = near
        .iter()
        .zip(profiles)
        .map(|(x, profile)| match profile.kind {
            profile::Kind::Current => *x,
            _ if past => *x,
            _ => x.map(|x| x - OLDER * deviation),
        })
        .collect();
    let mut order: Vec<_> = near.iter().flatten().copied().collect();
    order.sort_unstable_by(|a, b| b.total_cmp(a));
    let first = order.first().copied().unwrap_or(0.0);
    let last = order.get(DEPTH).or(order.last()).copied().unwrap_or(0.0);
    let meaning = |x: f64| ((x - last) / (first - last).max(LEAST_SPREAD)).max(0.0);

    let top = hits.first().map_or(1, |hit| hit.score.max(1)) as f64;
    let hits = hits.into_iter().map(|hit| (hit.path.clone(), hit));
    let mut by_words: HashMap<_, _> = hits.collect();
    let mut hits: Vec<(f64, Hit)> = vec![];
    for (((page, profile), found), near) in
        corpus.pages.iter().zip(profiles).zip(&found.near).zip(near)
    {
        let by_words = by_words.remove(&page.path);
        let words = by_words.as_ref().map(|hit| hit.score as f64 / top);
        // Whoever searches for the very text of a page means that page, whatever
        // the rest of it is about. One word alone says no such thing.
        let verbatim = whole.contains([' ', '-', '_', '/', '.'])
            && by_words.as_ref().is_some_and(|hit| hit.has_every_word)
            && contains(&normalize(&page.text), whole);
        let meaning = match verbatim && profile.kind != profile::Kind::Diary {
            true => Some(1.0),
            false => near.map(meaning),
        };
        let similarity = found.as_ref().map(|near| near.similarity);
        let score = match (words, meaning) {
            // Usually a diary loses enough by the rules for words. Where it does not,
            // having no vectors must not be an advantage.
            (Some(words), None) if past && !verbatim && profile.kind == profile::Kind::Diary => {
                (1.0 - MEANING) * words
            }
            // A diary, or its vectors are not made yet: it ranks by its words.
            (Some(words), None) => words,
            (Some(words), Some(meaning)) => (1.0 - MEANING) * words + MEANING * meaning,
            (None, Some(meaning)) if similarity >= Some(NEAR_ENOUGH) => MEANING * meaning,
            (None, _) => continue,
        };
        // Show the passage that did more for the score.
        let show = found
            .as_ref()
            .filter(|_| !verbatim && meaning.unwrap_or(0.0) > words.unwrap_or(0.0));
        let hit = match (by_words, show) {
            (Some(hit), None) => hit,
            (Some(hit), Some(_)) if hit.named == Named::Yes => hit,
            (hit, Some(near)) => match show_passage(page, profile, near, hit, &wanted) {
                Some(hit) => hit,
                None => continue,
            },
            (None, None) => continue,
        };
        let hit = Hit {
            score: (score * 1000.0).round() as usize,
            similarity,
            ..hit
        };
        hits.push((score, hit));
    }
    hits.sort_by(|(a_score, a), (b_score, b)| {
        b.named
            .cmp(&a.named)
            .then(a.last.cmp(&b.last))
            .then(b_score.total_cmp(a_score))
            .then(a.path.cmp(&b.path))
    });
    hits.into_iter().map(|(_, hit)| hit).collect()
}

/// Whether a text contains another one, not cut out of a longer word or number.
fn contains(text: &str, part: &str) -> bool {
    let joined = |a: Option<char>, b: Option<char>| {
        a.is_some_and(char::is_alphanumeric) && b.is_some_and(char::is_alphanumeric)
    };
    let (first, last) = (part.chars().next(), part.chars().next_back());
    text.match_indices(part).any(|(start, _)| {
        let after = text[start + part.len()..].chars().next();
        !joined(text[..start].chars().next_back(), first) && !joined(last, after)
    })
}

/// A place without the parts of words at its ends. None if there is no such place.
fn whole_words(text: &str, near: Range<usize>) -> Option<Range<usize>> {
    let Range { mut start, mut end } = near;
    let inside = text.get(start..end)?;
    if start > 0 && !text[..start].ends_with(char::is_whitespace) {
        start += inside.find(char::is_whitespace).unwrap_or(0);
    }
    if end < text.len() && !text[end..].starts_with(char::is_whitespace) {
        let cut = text[start..end].rfind(char::is_whitespace);
        end = cut.map_or(end, |cut| start + cut);
    }
    // One word that is longer than the passage is shown as it is.
    let kept = !text[start..end].trim().is_empty();
    Some(if kept { start..end } else { near })
}

/// A result that shows the best part of a passage. `hit` is what the search by
/// words found on the page, if anything.
fn show_passage(
    page: &Page,
    profile: &Profile,
    near: &Near,
    hit: Option<Hit>,
    wanted: &Wanted,
) -> Option<Hit> {
    let place = whole_words(&page.text, near.place.clone())?;
    let text = &page.text[place.clone()];
    let snippet = passage(text, &wanted.places_in(&Index::new(text)), wanted);
    let (start, end) = (place.start + snippet.start, place.start + snippet.end);
    let line_at = |offset: usize| {
        let before = page.text.as_bytes()[..offset].iter();
        1 + before.filter(|b| **b == b'\n').count()
    };
    let first_line = lines(page.text.get(near.section.clone())?).next()?;
    let heading = match first_line.strip_prefix('#') {
        Some(_) => first_line.trim_start_matches('#').trim(),
        None => &profile.title,
    };
    let passage_terms: Vec<_> = snippet
        .terms
        .iter()
        .map(|i| wanted.weights[*i].0.clone())
        .collect();
    let hit = hit.unwrap_or_else(|| Hit {
        path: page.path.clone(),
        title: clip(&profile.title, 160),
        heading: String::new(),
        line_start: 0,
        line_end: 0,
        anchor: None,
        digest: page.digest.clone(),
        navigation: page
            .nav
            .first()
            .map_or(String::new(), |n| format!("{}:{}", n.file, n.line)),
        kind: profile.kind,
        excerpt: String::new(),
        context: context(&page.text),
        matched_terms: passage_terms.clone(),
        passage_terms: vec![],
        partial_match: passage_terms.len() < wanted.terms.len(),
        exact_match: false,
        score: 0,
        excerpt_truncated: false,
        similarity: None,
        preference: usize::MAX,
        named: Named::No,
        last: false,
        has_every_word: false,
    });
    Some(Hit {
        heading: clip(heading, 160),
        line_start: line_at(start),
        line_end: line_at(end),
        excerpt: page.text[start..end].into(),
        excerpt_truncated: [near.section.start..start, end..near.section.end]
            .iter()
            .any(|rest| !page.text[rest.clone()].trim().is_empty()),
        passage_terms,
        ..hit
    })
}

#[cfg(test)]
mod tests {
    use super::contains;

    #[test]
    fn a_text_is_not_found_inside_longer_words() {
        for (text, part, expected) in [
            ("see error e12: no tap.", "e12: no tap", true),
            ("see error e123 or e12", "error e12", false),
            ("error e123, error e12", "error e12", true),
            ("in src/pump.rs", "pump.rs", true),
            ("in src/mypump.rs", "pump.rs", false),
            ("größe über", "ße über", false),
            ("a --dry-run", "--dry-run", true),
        ] {
            assert_eq!(contains(text, part), expected, "{part} in {text}");
        }
    }
}
