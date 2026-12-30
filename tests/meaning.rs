//! `trk find` and `trk prepare` with a model. The model is a toy made here: words
//! about the same subject have the same vector, and a text has their average.
use assert_cmd::Command;
use rustix::fs::{flock, FlockOperation};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command as Process;
use tempfile::TempDir;

const SUBJECTS: [&[&str]; 4] = [
    &["valve", "tap", "faucet"],
    &["tulip", "rose", "flower"],
    &["invoice", "bill", "payment"],
    &["ferry", "boat", "ship"],
];

/// Just enough of the protocol buffer encoding to write an ONNX file.
mod onnx {
    fn number(mut n: u64) -> Vec<u8> {
        let mut bytes = vec![];
        while n >= 0x80 {
            bytes.push(n as u8 | 0x80);
            n >>= 7;
        }
        bytes.push(n as u8);
        bytes
    }
    fn int(field: u64, n: u64) -> Vec<u8> {
        [number(field << 3), number(n)].concat()
    }
    fn bytes(field: u64, data: &[u8]) -> Vec<u8> {
        [&number(field << 3 | 2), &number(data.len() as u64), data].concat()
    }
    fn message(field: u64, parts: &[Vec<u8>]) -> Vec<u8> {
        bytes(field, &parts.concat())
    }
    fn node(kind: &str, inputs: &[&str], output: &str, attributes: &[Vec<u8>]) -> Vec<u8> {
        let mut parts: Vec<_> = inputs.iter().map(|i| bytes(1, i.as_bytes())).collect();
        parts.push(bytes(2, output.as_bytes()));
        parts.push(bytes(3, output.as_bytes()));
        parts.push(bytes(4, kind.as_bytes()));
        parts.extend_from_slice(attributes);
        message(1, &parts)
    }
    fn tensor_type(field: u64, name: &str, kind: u64) -> Vec<u8> {
        let any = |name: &str| message(1, &[bytes(2, name.as_bytes())]);
        let shape = match kind {
            7 => message(2, &[any("texts"), any("tokens")]),
            _ => message(2, &[any("texts"), any("one"), any("numbers")]),
        };
        let tensor = message(1, &[int(1, kind), shape]);
        message(field, &[bytes(1, name.as_bytes()), message(2, &[tensor])])
    }
    /// Looks up the row of each token and gives their average.
    pub fn average(table: &[Vec<f32>]) -> Vec<u8> {
        let numbers = table.iter().flatten().flat_map(|x| x.to_le_bytes());
        let table = message(
            5,
            &[
                int(1, table.len() as u64),
                int(1, table[0].len() as u64),
                int(2, 1),
                bytes(8, b"table"),
                bytes(9, &numbers.collect::<Vec<_>>()),
            ],
        );
        let axes = message(5, &[bytes(1, b"axes"), int(8, 1), int(20, 7)]);
        let graph = message(
            7,
            &[
                node("Gather", &["table", "input_ids"], "rows", &[]),
                node("ReduceMean", &["rows"], "last_hidden_state", &[axes]),
                bytes(2, b"toy"),
                table,
                tensor_type(11, "input_ids", 7),
                tensor_type(12, "last_hidden_state", 1),
            ],
        );
        [int(1, 8), graph, message(8, &[int(2, 13)])].concat()
    }
}

struct Wiki {
    tmp: TempDir,
    root: PathBuf,
}

/// The parts of a search result that say what was found.
fn found(v: &Value) -> Vec<(&str, &str)> {
    let hits = v["hits"].as_array().unwrap().iter();
    hits.map(|h| (h["path"].as_str().unwrap(), h["excerpt"].as_str().unwrap()))
        .collect()
}
fn paths(v: &Value) -> Vec<&str> {
    found(v).into_iter().map(|(path, _)| path).collect()
}
/// Warnings about search by meaning.
fn notices(v: &Value) -> Vec<&str> {
    let warnings = v["warnings"].as_array().unwrap().iter();
    warnings.map(|w| w.as_str().unwrap()).collect()
}

impl Wiki {
    fn new(pages: &[(&str, &str)]) -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("repo");
        let git = Process::new("git").args(["init", "-q"]).arg(&root).status();
        assert!(git.unwrap().success());
        let config = json!({"version":1,"mode":"in-tree","path":"wiki"});
        fs::write(root.join(".trapperkeeper.json"), config.to_string()).unwrap();
        let wiki = Self { tmp, root };
        for (path, text) in pages {
            wiki.write(path, text);
        }
        wiki.model("model", 0);
        wiki
    }
    fn write(&self, path: &str, text: &str) {
        let path = self.root.join("wiki").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn saved(&self, name: &str) -> PathBuf {
        self.root.join(".git/trk-cache").join(name)
    }
    /// Writes a model. In one with another `shift`, words mean something else.
    fn model(&self, name: &str, shift: usize) -> PathBuf {
        let folder = self.tmp.path().join(name);
        fs::create_dir_all(&folder).unwrap();
        let mut vocabulary = json!({"[UNK]":0,"[CLS]":1,"[SEP]":2});
        let size = SUBJECTS.len() + 1;
        let row = |place: usize, x: f32| -> Vec<f32> {
            (0..size)
                .map(|i| if i == place { x } else { 0.0 })
                .collect()
        };
        let mut table = vec![row(0, 0.0), row(size - 1, 0.1), row(0, 0.0)];
        for (subject, words) in SUBJECTS.iter().enumerate() {
            for (i, word) in words.iter().enumerate() {
                vocabulary[word] = json!(table.len());
                table.push(row((subject + i * shift) % SUBJECTS.len(), 1.0));
            }
        }
        let token = |t: &str| json!({"SpecialToken":{"id":t,"type_id":0}});
        let special = |t: &str, id: usize| json!({"id":t,"ids":[id],"tokens":[t]});
        let tokenizer = json!({
            "version":"1.0","truncation":null,"padding":null,"added_tokens":[],
            "normalizer":{"type":"BertNormalizer","clean_text":true,"handle_chinese_chars":true,"strip_accents":null,"lowercase":true},
            "pre_tokenizer":{"type":"BertPreTokenizer"},
            "post_processor":{"type":"TemplateProcessing",
                "single":[token("[CLS]"),{"Sequence":{"id":"A","type_id":0}},token("[SEP]")],
                "pair":[{"Sequence":{"id":"A","type_id":0}},{"Sequence":{"id":"B","type_id":1}}],
                "special_tokens":{"[CLS]":special("[CLS]",1),"[SEP]":special("[SEP]",2)}},
            "decoder":null,
            "model":{"type":"WordLevel","vocab":vocabulary,"unk_token":"[UNK]"}
        });
        fs::write(folder.join("tokenizer.json"), tokenizer.to_string()).unwrap();
        fs::write(folder.join("model.onnx"), onnx::average(&table)).unwrap();
        folder
    }
    fn cmd(&self, model: &str) -> Command {
        let mut c = Command::cargo_bin("trk").unwrap();
        c.current_dir(&self.root)
            .env_remove("TRK_TELEMETRY_DIR")
            .env_remove("TRK_MODEL_DIR")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null");
        if !model.is_empty() {
            c.env("TRK_MODEL_DIR", self.tmp.path().join(model));
        }
        c
    }
    /// Searches with a model, or without one if its name is empty.
    fn find(&self, model: &str, query: &str, options: &[&str]) -> (Option<i32>, Value) {
        let mut c = self.cmd(model);
        c.args(["find", query, "--json", "--no-telemetry", "--limit", "10"]);
        let out = c
            .args(["--max-chars", "12000"])
            .args(options)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stderr), "");
        let mut v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["search_id"].take();
        (out.status.code(), v)
    }
    fn prepare(&self, model: &str) -> (bool, String) {
        let out = self.cmd(model).arg("prepare").output().unwrap();
        let text = [out.stdout, out.stderr].concat();
        (out.status.success(), String::from_utf8(text).unwrap())
    }
}

const PUMP: (&str, &str) = (
    "pump.md",
    "# Pump room\nKeep it dry.\n\n## Water\nThe faucet is behind the boiler.\n",
);
const GARDEN: (&str, &str) = ("garden.md", "# Garden\nTulip and rose grow here.\n");
const MONEY: (&str, &str) = ("money.md", "# Money\nEvery invoice is kept for years.\n");

/// A wiki with more passages than a search makes vectors for.
fn large() -> Wiki {
    let wiki = Wiki::new(&[PUMP, GARDEN, MONEY]);
    for i in 0..100 {
        wiki.write(&format!("notes/{i}.md"), &format!("# Note {i}\nferry\n"));
    }
    wiki
}

#[test]
fn without_a_model_nothing_changes() {
    let wiki = Wiki::new(&[PUMP, GARDEN]);
    let (code, plain) = wiki.find("", "boiler", &[]);
    assert_eq!(code, Some(0));
    assert_eq!(plain["ranker"], "lexical-v3");
    assert_eq!(plain["warnings"], json!([]));
    assert_eq!(plain["coverage"]["passages"], Value::Null);
    assert_eq!(plain["hits"][0]["similarity"], Value::Null);
    assert_eq!(wiki.find("", "valve", &[]).0, Some(3));
    assert!(!wiki.saved("vectors").exists() && !wiki.saved("vectors.lock").exists());
    assert!(!wiki.prepare("").0);

    // Ways not to use a model that is configured.
    let git = |value: &str| {
        let args = ["config", "--local", "trk.modelDir", value];
        let mut git = Process::new("git");
        let git = git.args(args).current_dir(&wiki.root).status();
        assert!(git.unwrap().success());
    };
    git(wiki.tmp.path().join("model").to_str().unwrap());
    assert_eq!(wiki.find("", "valve", &[]).0, Some(0));
    assert_eq!(
        wiki.find("", "boiler", &["--words-only"]),
        (code, plain.clone())
    );
    let out = wiki
        .cmd("")
        .env("TRK_MODEL_DIR", "")
        .arg("prepare")
        .output();
    assert!(!out.unwrap().status.success());
    git("");
    assert_eq!(wiki.find("", "boiler", &[]), (code, plain));
}

#[test]
fn a_page_is_found_by_its_meaning_and_shows_the_passage() {
    let wiki = Wiki::new(&[PUMP, GARDEN, MONEY]);
    let (code, v) = wiki.find("model", "valve", &[]);
    assert_eq!((code, &v["status"]), (Some(0), &json!("ok")));
    assert_eq!(v["ranker"], "lexical-v3+meaning-v1");
    assert_eq!(v["warnings"], json!([]));
    assert_eq!(
        v["coverage"]["passages"],
        json!({"all":4,"without_vector":0})
    );
    assert_eq!(paths(&v), ["pump.md"]);
    let hit = &v["hits"][0];
    assert_eq!(hit["heading"], "Water");
    assert_eq!(
        (&hit["line_start"], &hit["line_end"]),
        (&json!(4), &json!(5))
    );
    assert_eq!(hit["excerpt"], "## Water\nThe faucet is behind the boiler.");
    assert_eq!(hit["excerpt_truncated"], false);
    assert_eq!(hit["matched_terms"], json!([]));
    assert_eq!(hit["partial_match"], true);
    assert!(hit["similarity"].as_f64().unwrap() > 0.9);
    // Something else is not made to fit.
    assert_eq!(wiki.find("model", "boat", &[]).0, Some(3));

    // Words and meaning together come before either of them.
    wiki.write(
        "words.md",
        "# Words\nThe word valve, and invoice bill payment.\n",
    );
    // In a tie it would come last, by its name.
    wiki.write("z-both.md", "# Both\nA valve or tap.\n");
    let (_, v) = wiki.find("model", "valve", &[]);
    assert_eq!(paths(&v)[0], "z-both.md");
    let mut all = paths(&v);
    all.sort_unstable();
    assert_eq!(all, ["pump.md", "words.md", "z-both.md"]);
    // A page of that very name stays first.
    wiki.write(
        "name.md",
        "# Tap valve\nSee the invoice, bill and payment.\n",
    );
    assert_eq!(paths(&wiki.find("model", "tap valve", &[]).1)[0], "name.md");

    let text = wiki
        .cmd("model")
        .args(["find", "faucet", "--no-telemetry"])
        .output();
    let text = String::from_utf8(text.unwrap().stdout).unwrap();
    assert!(text.contains("| ranker lexical-v3+meaning-v1\n"), "{text}");
    assert!(text.contains("; similarity: 0.9") || text.contains("; similarity: 1.0"));
}

#[test]
fn a_missing_or_broken_model_means_words_and_one_notice() {
    let wiki = Wiki::new(&[PUMP, GARDEN]);
    let onnx = fs::read(wiki.tmp.path().join("model/model.onnx")).unwrap();
    let cut = |name: &str, file: &str, bytes: &[u8]| {
        fs::write(wiki.model(name, 0).join(file), bytes).unwrap();
    };
    cut("empty", "model.onnx", b"");
    cut("half", "model.onnx", &onnx[..onnx.len() / 2]);
    cut(
        "pointer",
        "model.onnx",
        b"version https://example.com/v1\nsize 1\n",
    );
    cut("no-tokenizer", "tokenizer.json", b"{");
    // Tokens that the net has no row for.
    cut("small", "model.onnx", &onnx::average(&[vec![1.0, 0.0]]));
    cut(
        "zero",
        "model.onnx",
        &onnx::average(&vec![vec![0.0, 0.0]; 20]),
    );
    fs::remove_file(wiki.model("no-net", 0).join("model.onnx")).unwrap();
    for model in [
        "nowhere",
        "no-net",
        "empty",
        "half",
        "pointer",
        "no-tokenizer",
        "small",
        "zero",
    ] {
        for query in ["boiler", "valve"] {
            let (code, plain) = wiki.find("", query, &[]);
            let (with_code, mut with) = wiki.find(model, query, &[]);
            let notice = notices(&with);
            assert_eq!(notice.len(), 1, "{model}: {notice:?}");
            assert!(notice[0].starts_with("searched by words only, not by meaning: "));
            with["warnings"] = json!([]);
            assert_eq!((with_code, with), (code, plain), "{model}");
        }
        assert!(!wiki.prepare(model).0, "{model}");
    }
    let mut relative = wiki.cmd("");
    relative.args(["find", "boiler", "--no-telemetry", "--model-dir", "model"]);
    let text = String::from_utf8(relative.output().unwrap().stdout).unwrap();
    assert!(text.contains("must be an absolute path"), "{text}");
}

#[test]
fn changed_and_deleted_pages_are_never_found_by_their_old_text() {
    let wiki = Wiki::new(&[PUMP, GARDEN, MONEY]);
    assert_eq!(paths(&wiki.find("model", "flower", &[]).1), ["garden.md"]);
    // Same size, and the same time as far as the file system can tell.
    let file = wiki.root.join("wiki/garden.md");
    let time = fs::metadata(&file).unwrap().modified().unwrap();
    wiki.write("garden.md", "# Garden\nFerry and ship sail here\n");
    let changed = fs::File::options().write(true).open(&file).unwrap();
    changed.set_modified(time).unwrap();
    assert_eq!(wiki.find("model", "flower", &[]).0, Some(3));
    let (_, v) = wiki.find("model", "boat", &[]);
    assert_eq!(
        found(&v),
        [("garden.md", "# Garden\nFerry and ship sail here")]
    );
    fs::rename(&file, wiki.root.join("wiki/harbour.md")).unwrap();
    assert_eq!(paths(&wiki.find("model", "boat", &[]).1), ["harbour.md"]);
    fs::remove_file(wiki.root.join("wiki/harbour.md")).unwrap();
    assert_eq!(wiki.find("model", "boat", &[]).0, Some(3));
}

#[test]
fn vectors_of_different_models_are_never_mixed() {
    let wiki = large();
    assert!(wiki.prepare("model").0);
    assert_eq!(paths(&wiki.find("model", "valve", &[]).1)[0], "pump.md");
    let first = fs::read(wiki.saved("vectors")).unwrap();
    // In the other model "tap" is about flowers.
    wiki.model("other", 1);
    let (_, v) = wiki.find("other", "tap", &[]);
    assert!(notices(&v)[0].contains("have no vector yet"));
    assert_eq!(fs::read(wiki.saved("vectors")).unwrap(), first);
    assert!(wiki.prepare("other").1.contains("104 of them new"));
    assert_eq!(paths(&wiki.find("other", "tap", &[]).1)[0], "garden.md");

    // The same folder and file size, with other contents. What trk knows of a file
    // is only remembered once the file is a little older.
    std::thread::sleep(std::time::Duration::from_millis(3100));
    let (old, new) = (wiki.tmp.path().join("model"), wiki.tmp.path().join("other"));
    let size = |folder: &PathBuf| fs::metadata(folder.join("model.onnx")).unwrap().len();
    assert_eq!(size(&old), size(&new));
    assert!(wiki.prepare("model").0);
    fs::copy(new.join("model.onnx"), old.join("model.onnx")).unwrap();
    let (_, v) = wiki.find("model", "tap", &[]);
    assert!(notices(&v)[0].contains("have no vector yet"));
}

#[test]
fn a_large_wiki_is_prepared_once_and_searches_add_small_changes() {
    let wiki = large();
    let (code, v) = wiki.find("model", "valve", &[]);
    assert_eq!(code, Some(3));
    assert_eq!(notices(&v).len(), 1);
    assert!(notices(&v)[0].contains("`trk prepare` makes them"));
    assert!(!wiki.saved("vectors").exists());

    let (ok, text) = wiki.prepare("model");
    assert!(ok && text.contains("104 of them new"), "{text}");
    assert!(wiki.prepare("model").1.contains(", 0 of them new"));
    assert_eq!(paths(&wiki.find("model", "valve", &[]).1), ["pump.md"]);

    wiki.write("garden.md", "# Garden\nThe tap for the hose.\n");
    let (_, v) = wiki.find("model", "valve", &[]);
    assert_eq!(notices(&v), [""; 0]);
    let mut both = paths(&v);
    both.sort_unstable();
    assert_eq!(both, ["garden.md", "pump.md"]);
    assert!(wiki.prepare("model").1.contains(", 0 of them new"));

    // More than one search makes, but few enough to go on: 70 of 804.
    for i in 0..700 {
        wiki.write(&format!("more/{i}.md"), &format!("# More {i}\nferry\n"));
    }
    assert!(wiki.prepare("model").0);
    for i in 0..70 {
        wiki.write(&format!("more/{i}.md"), &format!("# More {i}\nship\n"));
    }
    let missing = || {
        let (_, v) = wiki.find("model", "valve", &[]);
        assert_eq!(notices(&v), [""; 0]);
        v["coverage"]["passages"]["without_vector"]
            .as_u64()
            .unwrap()
    };
    let first = missing();
    assert!((1..70).contains(&first), "{first}");
    assert!((0..20).any(|_| missing() == 0));
}

#[test]
fn one_builder_at_a_time_and_nobody_waits_for_it() {
    let wiki = large();
    assert!(wiki.prepare("model").0);
    wiki.write("garden.md", "# Garden\nThe tap for the hose.\n");
    let before = fs::read(wiki.saved("vectors")).unwrap();
    let lock = fs::File::open(wiki.saved("vectors.lock")).unwrap();
    flock(&lock, FlockOperation::NonBlockingLockExclusive).unwrap();
    // The changed page has no vector yet. It is still found by its words.
    let (_, v) = wiki.find("model", "valve", &[]);
    assert_eq!((paths(&v), notices(&v)), (vec!["pump.md"], vec![]));
    assert_eq!(v["coverage"]["passages"]["without_vector"], 1);
    assert_eq!(paths(&wiki.find("model", "hose", &[]).1)[0], "garden.md");
    let (ok, text) = wiki.prepare("model");
    assert!(ok && text.contains("Nothing done"), "{text}");
    assert_eq!(fs::read(wiki.saved("vectors")).unwrap(), before);
    fs::remove_file(wiki.saved("vectors")).unwrap();
    let (_, v) = wiki.find("model", "valve", &[]);
    assert!(notices(&v)[0].contains("another trk is making them now"));
    drop(lock);
    assert!(wiki.prepare("model").1.contains("104 of them new"));
}

#[test]
fn saved_vectors_are_private_optional_and_checked() {
    let wiki = Wiki::new(&[PUMP, GARDEN]);
    let (_, v) = wiki.find("model", "valve", &["--no-cache"]);
    assert!(notices(&v)[0].contains("have no vector yet"));
    assert!(!wiki.saved("").exists());

    let good = wiki.find("model", "valve", &[]);
    let file = wiki.saved("vectors");
    let mode = |path: &PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        (mode(&file), mode(&wiki.saved("vectors.lock"))),
        (0o600, 0o600)
    );
    let bytes = fs::read(&file).unwrap();
    for word in ["faucet", "boiler", "pump", "garden"] {
        assert!(!bytes.windows(word.len()).any(|w| w == word.as_bytes()));
    }
    // Saved vectors are used, though nothing is written.
    assert_eq!(wiki.find("model", "valve", &["--no-cache"]), good);

    // A trk that knows nothing of vectors leaves them alone.
    wiki.write("more.md", "# More\nNothing.\n");
    wiki.find("", "boiler", &[]);
    assert_eq!(fs::read(&file).unwrap(), bytes);
    fs::remove_file(wiki.root.join("wiki/more.md")).unwrap();

    let mut damaged = bytes.clone();
    let last = damaged.len() - 1;
    damaged[last] ^= 0x40;
    for bytes in [&damaged[..], &bytes[..bytes.len() / 2], b""] {
        fs::write(&file, bytes).unwrap();
        assert_eq!(wiki.find("model", "valve", &[]), good);
        assert_eq!(wiki.find("model", "valve", &["--no-cache"]), good);
    }
    // Others could have put anything in it.
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let (_, v) = wiki.find("model", "valve", &["--no-cache"]);
    assert!(notices(&v)[0].contains("have no vector yet"));
}

#[test]
fn a_diary_has_no_vectors_and_that_is_no_advantage() {
    let diary = "# Work log\n## 2026-01-01\nOld tap, bill, ferry, rose.\n## 2026-01-02\nvalve\n";
    let wiki = Wiki::new(&[
        ("work-log.md", diary),
        ("tap.md", "# Tap\nThe old faucet, tap and valve.\n"),
        GARDEN,
        ("harbour.md", "# Harbour\nThe ferry and the ship.\n"),
    ]);
    let (_, v) = wiki.find("model", "old tap bill", &[]);
    assert_eq!(v["coverage"]["passages"]["all"], 3);
    assert_eq!(paths(&v)[..2], ["tap.md", "work-log.md"]);
    assert_eq!(v["hits"][1]["similarity"], Value::Null);
}

#[test]
fn exact_text_is_not_buried_by_pages_about_the_subject() {
    let about = "Every invoice, bill and payment is kept.\n".repeat(6);
    let text = "tap reader error E12 in src/lamp-unit.rs";
    let accounts = format!("# Accounts\n{about}The terminal said: {text}\n");
    let pages = [
        ("accounts.md", accounts.as_str()),
        (
            "tap-a.md",
            "# Tap\nThe tap, valve and faucet. A reader error is rare.\n",
        ),
        ("tap-b.md", "# Faucet\nTap and valve; error E12 reader.\n"),
        ("tap-c.md", "# Valve\nThe tap reader and its error lamp.\n"),
        ("harbour.md", "# Harbour\nThe ferry and the ship.\n"),
    ];
    let wiki = Wiki::new(&pages);
    // As it is, pasted with quotes, and with another line break. Then a part that
    // ends within a path, and text about the past.
    for query in [
        text,
        "`Tap reader  error E12 in src/lamp-unit.rs`",
        "tap reader error E12",
    ] {
        let (_, v) = wiki.find("model", query, &[]);
        assert_eq!(v["ranker"], "lexical-v3+meaning-v1");
        assert_eq!(paths(&v)[0], "accounts.md", "{query}");
        assert!(found(&v)[0].1.contains(text), "{query}");
    }
    wiki.write(
        "lamp.md",
        &format!("# Money\n{about}See src/lamp-unit.rs.\n"),
    );
    wiki.write("other.md", "# Other\nThe lamp unit, or rs.\n");
    let (_, v) = wiki.find("model", "lamp-unit.rs", &[]);
    let mut first = paths(&v)[..2].to_vec();
    first.sort_unstable();
    assert_eq!(first, ["accounts.md", "lamp.md"]);

    // A diary has no vectors, also not in a search with a word such as "old".
    let diary = "# Work log\n## 2026-01-01\ncannot open old tap file\n";
    wiki.write("work-log.md", diary);
    let (_, v) = wiki.find("model", "cannot open old tap file", &[]);
    assert_eq!(paths(&v)[0], "work-log.md");
}

#[test]
fn many_searches_at_once_with_a_model_see_current_pages() {
    let wiki = large();
    assert!(wiki.prepare("model").0);
    std::thread::scope(|scope| {
        for thread in 0..6 {
            let wiki = &wiki;
            scope.spawn(move || {
                for i in 0..5 {
                    if thread == 0 {
                        let subject = ["tulip", "invoice"][i % 2];
                        wiki.write("garden.md", &format!("# Garden\n{subject} {i}\n"));
                    }
                    let (_, v) = wiki.find("model", "valve", &[]);
                    assert_eq!(notices(&v), [""; 0]);
                    assert_eq!(paths(&v), ["pump.md"]);
                }
            });
        }
    });
    let (_, v) = wiki.find("model", "flower", &[]);
    assert_eq!(found(&v), [("garden.md", "# Garden\ntulip 4")]);
    assert_eq!(v["coverage"]["passages"]["without_vector"], 0);
}
