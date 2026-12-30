# Trapperkeeper

Trapperkeeper is a small Rust CLI for maintaining an LLM-oriented wiki inside a
codebase. The wiki stores compiled project knowledge so future coding-agent
sessions can read the table of contents, index, and synthesized pages before
re-deriving the same context from source.

The installed binary is `trk`.

## Installation

### Prerequisites

- Git
- Rust and Cargo 1.94 or newer, installed with [rustup](https://rustup.rs/) or your
  package manager

### Install from GitHub

```sh
cargo install --git https://github.com/coobeeyon/trapperkeeper.git --bin trk
```

Confirm the binary is available:

```sh
trk --help
```

### Install from a local checkout

```sh
git clone https://github.com/coobeeyon/trapperkeeper.git
cd trapperkeeper
cargo install --path . --bin trk
```

For development, build and test with:

```sh
cargo build
cargo test
```

## Quick Start

Run these commands from the root of the repository that should get a wiki.

Initialize the default orphan-branch wiki:

```sh
trk init
```

This creates the `trapperkeeper` branch, checks it out as the gitignored
`.trapper_keeper/` worktree, writes `.trapperkeeper.json`, and configures
`log.md` with `merge=union`.

Alternatively, store the wiki as a normal committed directory:

```sh
trk init --in-tree docs/wiki
```

If you already have a partial in-tree wiki, adopt it without clobbering existing
files:

```sh
trk init --in-tree docs/wiki --adopt
```

## Agent Setup

Trapperkeeper can wire `trk prime` into supported coding-agent startup hooks.

For Claude Code:

```sh
trk setup claude
```

For Codex:

```sh
trk setup codex
```

Both setup commands are idempotent and merge with existing configuration.

## Usage

Print the wiki instructions and current retrieval context:

```sh
trk prime
```

## Finding compiled knowledge

`trk find "release approval"` searches the local wiki discovered from the
current repository (including subdirectories and both storage modes). It reads
every `.md` file in the wiki folder and its subfolders, linked or not, so a page
needs no entry anywhere to be found. It does not search conversation history,
external URLs or Git history, or follow symlinks. Hidden files and folders are
passed over, and so is anything an in-tree wiki's `.gitignore` files leave out,
such as build output, except `sources/`, `index.md` and `toc.md`. A link in
`index.md` or `toc.md` still brings such a page in. The output says how many files
and folders Git ignores and names the first few. It works offline and without a daemon. It searches by words, and also by meaning if
you give it a model; see [Search by meaning](#search-by-meaning).
It saves where the words of each page are, so that the next search only goes through
pages that changed; see [Saved search data](#saved-search-data).

`index.md` and `toc.md` are optional. Where they exist, their entries are hints:
the phrases on an `index.md` line count as names of the page it links to, and a
`toc.md` line adds a little. The two files themselves are not results.

A page can describe itself with two optional lines, placed before its first
subheading:

```markdown
# Release workflow

Also called: shipping, deploy-prod, "cannot publish: missing approval"
Page kind: current
```

- **`Also called:`** lists other names people may search for, separated by commas,
  semicolons or ` / `: nicknames, error text, commands. Put a name that contains a
  separator in quotes or backticks. The words count as much as a heading. A search
  for exactly one of the names, brackets and punctuation included, puts the page
  first; only a current page whose own name, title or heading is the same comes
  before an older page.
- **`Page kind:`** is `current`, `history` (superseded or archived text) or `diary`
  (a running log). History keeps 60% of its score, so it ranks below current pages
  unless it matches clearly better. A diary keeps 40%, but a search for exactly its
  title counts as one of its other names. The wiki's own `log.md` comes after every
  other matching page, unless the search is exactly its path or one of its other
  names. These rules are off when the search asks about the past with a word such
  as "history", "old", "previous" or "earlier". Any other value gives a warning and
  counts as `current`.

Capitals do not matter, and either line may be a list item, a quote or have a bold
label. Lines inside fenced code are ignored. Without a `Page kind:` line the kind
is guessed, and a page is taken as current when in doubt:

- **Diary:** `log.md`, and pages named as a log, ledger, journal or diary whose
  headings are mostly dated.
- **History:** files in `sources/`; pages whose file name ends in "history" or
  "archive", or that are in a folder of that name; and pages whose first line or
  `Status:` line is a statement such as "Superseded by the new plan" or
  "Historical snapshot".

The deterministic `lexical-v3` ranker adds up matches in the passage, its heading,
the page title, the page's other names, and its opening text and file name, with
logarithmic corpus rarity weighting. Query words that are neighbours in the text
too count extra. Exact multiword names and identifiers receive priority. Other
results favor actual passage evidence over matches in names only, then weighted
relevance rather than raw matched-word counts. Leading bold record labels receive
a topic boost. Bounded overlapping windows reach matches deep inside long
paragraphs; reported `passage_terms` describe only the returned excerpt, not
distant words in its section. A conservative trailing-s fold matches simple
English plurals, and the ending of a contraction or possessive is dropped; it is
not a general stemmer or synonym model. Scores are not comparable across ranker
versions; telemetry records the version for before/after analysis.
It returns one section per page, deduplicated, with source path/lines, page kind,
navigation origin if any, SHA-256 digest, dates/status context where present, and
coverage warnings.
Scores are ordering signals, not confidence or proof. This is lexical matching:
paraphrases can miss, older sections can rank highly, and a few shared words can
produce irrelevant lower-ranked results. Read the citation and verify current
facts before acting. The search by meaning helps with paraphrases, but it always
finds something near, which need not be an answer. Known-page reads and scoped `rg` remain appropriate.

Use `--json` for schema-versioned output. `navigation` is an empty string when no
index entry points to the page. `--query-stdin` reads one UTF-8 literal
query instead of a positional argument; neither form executes the query.
Limits: 1,024 query characters / 64 words; 1–10 results (default 3); rendered
output 1,024–12,000 Unicode characters (default 6,000), **not model tokens**.
Each excerpt is at most 600 characters. Lower results may be omitted to meet the
budget, even all results at a small budget; `matched_pages` and `truncated`
distinguish this from a miss. Unusable metadata budgets return an error.

Exit codes: 0 = results or partial coverage (inspect `hits`); 3 = no match in
complete declared coverage; 2 = invalid input/budget; 1 = unavailable wiki, which
includes a wiki folder without any `.md` file.
An empty `partial` result does not prove that knowledge is absent.

One search reads at most 64 MiB, rejected files included, and 10,000 pages. There is no separate limit per
page. In a larger wiki the largest files are left out first, and files in
`sources/` before any page. The folder walk stops at 100,000 entries or 16 levels.
The root `index.md` and `toc.md` are bounded to 4 MiB each, 10,000 links per file,
64 entries per target across both files, and 4 KiB per entry. A navigation file
that cannot be read, or has too many links, gets a warning saying that its routing
is lost; the pages are still searched.
Non-UTF-8, nonregular, hard-linked and symlinked files, symlinked folders and
traversing link targets are excluded. Nothing is left out silently: every excluded
file or folder is counted, marks coverage partial, and the first few are named in
a warning with the reason. Descriptor-relative reads prevent pages
from escaping the configured canonical wiki root. The configured path must be
repository-relative without `..`, and its canonical root must remain within
the repository (including in orphan mode). External wiki-root symlinks are
not supported by find. The implementation currently
requires Unix. Results identify the bytes read, plus Git revision and dirty state;
they are **not an atomic snapshot** of concurrently edited files. Changed files
during a read and revision changes during a scan are reported; edits between
individual file reads can still produce a mixed snapshot.

### Saved search data

`trk find` keeps one file, `trk-cache/search`, in the Git directory of the wiki's
worktree (`git -C <wiki> rev-parse --absolute-git-dir`). Git neither tracks it nor
shows it in `git status`, and it goes away with the worktree. It only makes searches
faster: results are the same without it, and it can be deleted at any time.

- **Never stale.** Each search still reads every page. Saved data is only used for a
  page whose bytes have the SHA-256 digest it was saved under, so file times do not
  matter. Text in the results always comes from the page itself.
- **Private.** The file holds the words of the pages. Folder and file are owner-only
  (0700 and 0600). They are not used if they belong to someone else, are open to
  others, or are links.
- **Bounded.** It holds the pages of the wiki as last searched and nothing older, in
  about 70% of their size, and is not saved above 128 MiB.
- **Safe to share.** Searches read it without waiting. One at a time replaces it as
  a whole; another one that wants to does without. A checksum over the file and its
  format exposes damage, and data from a version of `trk` with another format.

Where it cannot be read or written, for instance in a read-only checkout, each search
goes through all pages. `--no-cache` does the same on purpose and saves nothing.

### Search by meaning

A small language model can turn texts into vectors that are near each other when the
texts mean similar things. With one, `trk find` ranks pages by words and meaning
together, and finds a page that uses none of the words of the search. **Without a
configured model nothing changes**, and `trk` does not mention it.

`trk` never downloads anything. Put two files of
[bge-small-en-v1.5](https://huggingface.co/BAAI/bge-small-en-v1.5) in a folder:
`tokenizer.json`, and `onnx/model.onnx` as `model.onnx` (133 MB, SHA-256
`828e1496d7fabb79cfa4dcd84fa38625c0d3d21da474a00f08db0f559940cf35`, at revision
`5c38ec7c405ec4b44b94cc5a9bb96e735b38267a`). Then, in the repository:

```sh
git config --local trk.modelDir /absolute/path/to/folder
trk prepare
```

`--model-dir` overrides `TRK_MODEL_DIR`, then Git `trk.modelDir`; an empty value means
no model. `--words-only` leaves it out of one search. The settings were measured with
this model. Another BERT-like one may run, but its results have not been measured.

**When vectors are made.** Each page is cut at its headings and into overlapping
passages of 336 tokens, and each passage gets a vector.

- `trk prepare` makes all that are missing. It is for the first time, after a very large
  change, and after a new version or model. A first run takes about 5 minutes for
  13,000 passages (13 MB of pages). It uses half the processors, at most 4
  (`--threads`), at low priority, tells how far it is, and saves every 30 seconds, so
  a stopped run goes on where it was.
- A search makes up to 64 missing ones itself, within half a second, so that the usual
  small changes need nothing else. Small wikis never need `trk prepare`.
- Only one process at a time makes vectors. Other searches do not wait: a page whose
  vectors are not ready is ranked by its words and the vectors it has.
- If more than 10% would still be missing, the search uses words only and says so in
  one warning. It does the same if the model is missing or cannot be used.

**What is saved.** One more file next to the saved search data, `trk-cache/vectors`,
with about 1.6 KB for each passage and the same permissions. It holds no text, but
vectors tell something about the text they were made from. A vector is found by the
SHA-256 digest of the text that the model read, so a changed text never has an old
vector, and the file is only used with the very model files that made it. Vectors
of text that is gone are kept until they are 25% of the others, or until the next
`trk prepare`. The file is not saved above 128 MiB, about 80,000 passages. `--no-cache`
uses saved vectors, but makes and saves none.

**How pages are ranked.** Half of the score is words, relative to the best page. The
other half is the similarity of the page's nearest passage, from 1 for the nearest page
to 0 for the 101st. A page that contains the whole search word for word, such as a pasted
error text or identifier, counts as the nearest. History loses one standard deviation of similarity, unless the search asks
about the past. A page whose own name is the search still comes first and the wiki's `log.md` last.
Diaries get no vectors, because some part of them is near to anything. A page without a
word of the search is only a result from a similarity of 0.68 on.
The excerpt shows the passage that did more for the score. Results then have the ranker
`lexical-v3+meaning-v1`, a score of up to about 1,000, a `similarity`, and in JSON
`coverage.passages` with the number of passages and of those without a vector.

In a wiki of 460 pages a search takes 0.05 to 0.1 s longer, and about 210 MB of memory
instead of 70.

## Private retrieval telemetry

Telemetry is off by default. To opt in for a repository, choose a private,
absolute path **outside tracked repositories**:

```sh
git config --local trk.telemetryDir /absolute/private/path/trk-events
trk find "release approval" --actor example-peer --episode example-session
trk feedback <SEARCH_ID> --outcome useful --rank 1
trk telemetry --days 7
```

`--telemetry-dir` overrides `TRK_TELEMETRY_DIR`, then Git `trk.telemetryDir`.
`--no-telemetry` overrides all three. No telemetry is sent over the network.
Directories are created owner-only (0700); logs require 0600 with no symlink or
hard-link targets. Every directory component is opened without following
symlinks. Locations within Git worktrees, Git metadata or bare repositories
are rejected before creating logs. An inaccessible or unsafe location is an
error, not an empty report. Git global config can intentionally opt in all repositories.

Receipts record successful, partial, no-match and failed searches, ranker version,
query hash/length, corpus revision/digest/coverage, returned paths/digests/ranks,
output size, truncation, exit code and search/render latency. Latency excludes
log synchronization and stdout delivery; receipts do not prove the agent read
the result. Explicit `--actor` / `--episode` override `TRK_ACTOR` / `TRK_EPISODE`;
actor also accepts `MYBUDDY_PEER_ID`, episode falls back to `CODEX_SESSION_ID` or
`CLAUDE_SESSION_ID`. A MyBuddy bootstrap **basename only** is recorded as an
unverified origin hint when available; its contents are never read.

Literal queries are omitted unless `--log-query` or Git `trk.logQueries=true`
explicitly opts in. Excerpts are never logged. Hashes are not anonymization:
queries may be guessable, and paths/identities are sensitive. Keep logs private.
Use raw-query opt-in only for an appropriate private evaluation.

Feedback outcomes are `useful`, `irrelevant`, `missing`, `stale`, `incorrect`.
Feedback must reference a logged search from the last 30 days and, if specified,
a rank actually returned. The report summarizes searches, status, actor, returned
pages, latency, output size and latest feedback per search/rank. Feedback is a
reported judgment, not independently verified correctness; no feedback means
unknown. Reported page counts are appearances, not confirmed reads. This covers
**logged `trk find` only**, not direct file/SQL access or all eligible episodes.
Pair aggregate counts with sampled evidence review to improve navigation and
detect stale or incomplete knowledge; do not optimize for more searches.

Daily JSONL files are capped at 16 MiB. Reports read at most the last 30 days;
older files are retained, not automatically deleted. Apply the instance's private
retention policy separately. Appends use nonblocking locks; a busy/full/unsafe
log produces a visible warning and `telemetry: failed`, without breaking useful
retrieval. These failed receipts are not available to the report, so the report
is not a complete attempt denominator. Disable logging with `--no-telemetry` or
remove the Git setting; no wiki content or history is changed by a lookup.

In initialized repositories, agents should read the wiki before exploring source
files:

- `toc.md` for top-down navigation
- `index.md` for lookup by concept, command, filename, or error text
- `pages/` for synthesized architecture, decisions, and module knowledge
- `log.md` for append-only wiki activity

There is no `trk write` command. Update wiki files directly when useful
understanding crystallizes.

For the default orphan-branch mode:

```sh
git -C .trapper_keeper status
git -C .trapper_keeper add -A
git -C .trapper_keeper commit -m "Update trapperkeeper wiki"
```

For in-tree mode, commit the wiki files with the rest of the repository.

## Commands

```text
trk init [--in-tree <PATH>] [--adopt]
trk setup claude
trk setup codex
trk prime
trk find "release approval" [--json] [--limit 3] [--max-chars 6000] [--no-cache]
trk find --query-stdin
trk find "release approval" [--model-dir <FOLDER>] [--words-only]
trk prepare [--model-dir <FOLDER>] [--threads 4]
trk feedback <SEARCH_ID> --outcome useful [--rank 1]
trk telemetry [--days 7]
```

## Storage Modes

Default orphan mode keeps wiki history separate from code history while still
traveling with the repository through Git. In-tree mode keeps the wiki visible
in normal code review and is useful when human collaborators should read or edit
the wiki without using a separate worktree.
