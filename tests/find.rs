use assert_cmd::Command;
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use tempfile::TempDir;

struct Repo {
    _tmp: TempDir,
    root: PathBuf,
    wiki: PathBuf,
}
impl Repo {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("repo");
        let wiki = root.join("wiki");
        assert!(Process::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()
            .unwrap()
            .success());
        fs::create_dir_all(wiki.join("pages")).unwrap();
        fs::write(
            root.join(".trapperkeeper.json"),
            json!({"version":1,"mode":"in-tree","path":"wiki"}).to_string(),
        )
        .unwrap();
        fs::write(wiki.join("toc.md"),"# Contents\n- [Release workflow](pages/releases.md) — releases and deployment\n- [Queue](pages/queue.md)\n").unwrap();
        fs::write(wiki.join("index.md"),"- **shipping / release authority / deploy-prod** — [Release](pages/releases.md#permission)\n- **queue / pending messages** — [Queue](pages/queue.md)\n").unwrap();
        fs::write(wiki.join("pages/releases.md"),"# Release workflow\nStatus: current, verified 2026-01-01\n## Permission\nShipping requires an explicit release decision.\nDo not infer deployment from service health.\n## History\nAn older release used a manual copy.\n").unwrap();
        fs::write(
            wiki.join("pages/queue.md"),
            "# Pending queue\n## Recovery\nMessages survive a process restart.\n",
        )
        .unwrap();
        Self {
            _tmp: tmp,
            root,
            wiki,
        }
    }
    fn cmd(&self) -> Command {
        let mut c = Command::cargo_bin("trk").unwrap();
        c.current_dir(&self.root)
            .env_remove("TRK_TELEMETRY_DIR")
            .env_remove("TRK_MODEL_DIR")
            .env_remove("TRK_ACTOR")
            .env_remove("TRK_EPISODE")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null");
        c
    }
    fn find(&self, q: &str) -> Value {
        let out = self
            .cmd()
            .args(["find", q, "--json", "--no-telemetry"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn log(&self) -> PathBuf {
        self._tmp.path().join("private-events")
    }
}
fn paths(v: &Value) -> Vec<&str> {
    v["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["path"].as_str().unwrap())
        .collect()
}
fn logs(path: &Path) -> Vec<Value> {
    fs::read_dir(path)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .flat_map(|p| {
            fs::read_to_string(p)
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
fn finds_aliases_sections_and_deduplicates_with_provenance() {
    let r = Repo::new();
    let v = r.find("release authority");
    assert_eq!(v["status"], "ok");
    assert_eq!(v["hits"].as_array().unwrap().len(), 1);
    let h = &v["hits"][0];
    assert_eq!(h["path"], "pages/releases.md");
    assert_eq!(h["heading"], "Permission");
    assert_eq!(h["anchor"], "permission");
    assert!(h["digest"].as_str().unwrap().len() == 64);
    assert!(h["context"].as_str().unwrap().contains("verified"));
    assert_eq!(
        r.find("deploy-prod")["hits"][0]["path"],
        "pages/releases.md"
    );
}
#[test]
fn ranking_is_stable_and_repetition_does_not_win() {
    let r = Repo::new();
    fs::write(
        r.wiki.join("pages/queue.md"),
        format!("# Queue\n{}", "shipping release authority\n".repeat(400)),
    )
    .unwrap();
    let a = r.find("shipping");
    let b = r.find("shipping");
    assert_eq!(a["hits"], b["hits"]);
    assert_eq!(a["hits"][0]["path"], "pages/releases.md");
}
#[test]
fn ranked_output_is_capped_in_both_formats() {
    let r = Repo::new();
    for name in ["releases", "queue"] {
        fs::write(
            r.wiki.join(format!("pages/{name}.md")),
            format!(
                "# {name}\n{}\n",
                "release messages evidence with enough surrounding context. ".repeat(12)
            ),
        )
        .unwrap();
    }
    for as_json in [false, true] {
        let mut cmd = r.cmd();
        cmd.args([
            "find",
            "release messages",
            "--max-chars",
            "1800",
            "--limit",
            "10",
        ]);
        if as_json {
            cmd.arg("--json");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.chars().count() <= 1800);
        if as_json {
            let v: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v["truncated"], true);
        }
    }
}
#[test]
fn literal_queries_stdin_and_validation_do_not_execute_shell() {
    let r = Repo::new();
    let out = r
        .cmd()
        .args(["find", "--query-stdin", "--json"])
        .write_stdin("shipping $(touch OWNED)")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(!r.root.join("OWNED").exists());
    for q in ["", "the and how", "shipping\u{1b}[31m"] {
        r.cmd().args(["find", q, "--json"]).assert().code(2);
    }
    r.cmd()
        .args(["find", "--query-stdin"])
        .write_stdin("x".repeat(4097))
        .assert()
        .code(2);
    r.cmd()
        .args(["find", "x", "--limit", "11"])
        .assert()
        .code(2);
    r.cmd()
        .args(["find", "x", "--max-chars", "20", "--json"])
        .assert()
        .code(2);
}
#[test]
fn no_match_partial_and_unavailable_are_distinct() {
    let r = Repo::new();
    let out = r
        .cmd()
        .args(["find", "zyxwvut", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["status"], "no_match");
    fs::remove_file(r.wiki.join("pages/queue.md")).unwrap();
    let v = r.find("zyxwvut");
    assert_eq!(v["status"], "partial");
    assert_eq!(v["hits"], json!([]));
    fs::remove_file(r.wiki.join("index.md")).unwrap();
    fs::remove_file(r.wiki.join("toc.md")).unwrap();
    // Neither navigation file is needed, but the wiki itself is.
    let v = r.find("shipping");
    assert_eq!(v["status"], "ok");
    assert_eq!(v["hits"][0]["path"], "pages/releases.md");
    fs::rename(&r.wiki, r.root.join("moved")).unwrap();
    r.cmd()
        .args(["find", "shipping", "--json"])
        .assert()
        .code(1);
    fs::rename(r.root.join("moved"), &r.wiki).unwrap();
    fs::remove_file(r.root.join(".trapperkeeper.json")).unwrap();
    r.cmd()
        .args(["find", "shipping", "--json"])
        .assert()
        .code(1);
}
#[test]
fn traversal_symlinks_hardlinks_and_devices_are_not_read() {
    let r = Repo::new();
    fs::write(r.root.join("outside.md"), "PRIVATE_SENTINEL").unwrap();
    symlink(r.root.join("outside.md"), r.wiki.join("link.md")).unwrap();
    symlink(&r.root, r.wiki.join("escape")).unwrap();
    fs::hard_link(r.root.join("outside.md"), r.wiki.join("hard.md")).unwrap();
    assert!(Process::new("mkfifo")
        .arg(r.wiki.join("pipe.md"))
        .status()
        .unwrap()
        .success());
    fs::write(r.wiki.join("index.md"),format!("[a](../outside.md)\n[b](%2e%2e/outside.md)\n[c](link.md)\n[d](escape/outside.md)\n[e](hard.md)\n[f]({})\n[g](pipe.md)\n",r.root.join("outside.md").display())).unwrap();
    let v = r.find("PRIVATE_SENTINEL");
    assert_eq!(v["status"], "partial");
    assert_eq!(v["hits"], json!([]));
    assert!(!v.to_string().contains("PRIVATE_SENTINEL"));
}

#[test]
fn passage_coverage_beats_broad_navigation_aliases() {
    let r = Repo::new();
    fs::write(r.wiki.join("index.md"), "- **queue recovery release shipping** — [Queue](pages/queue.md)\n- **queue recovery release shipping** — [Release](pages/releases.md)\n").unwrap();
    fs::write(r.wiki.join("pages/queue.md"), "# Queue\n## Unrelated\nShipping an unrelated parcel.\n## Recovery\nRelease shipping needs queue recovery.\n").unwrap();
    let v = r.find("release shipping queue recovery");
    assert_eq!(v["hits"][0]["path"], "pages/queue.md");
    assert_eq!(v["hits"][0]["heading"], "Recovery");
    assert_eq!(v["hits"][0]["passage_terms"].as_array().unwrap().len(), 4);
}

#[test]
fn giant_navigation_entries_are_bounded_and_reported() {
    let r = Repo::new();
    fs::write(
        r.wiki.join("index.md"),
        format!("{}\n", "[shipping](pages/releases.md) ".repeat(2000)),
    )
    .unwrap();
    let v = r.find("shipping");
    assert_eq!(v["status"], "partial");
    assert!(v["coverage"]["excluded"].as_u64().unwrap() > 0);
}

#[test]
fn entity_passage_beats_generic_intro_and_scattered_log_mentions() {
    let r = Repo::new();
    fs::write(r.wiki.join("index.md"), "- **leads / prospect / Northstar account** — [Prospects](pages/releases.md)\n- **billing / work history** — [Log](pages/queue.md)\n").unwrap();
    fs::write(r.wiki.join("pages/releases.md"), "# Prospects and pipeline\nConcepts: prospect list, clients and leads.\n## Active leads\n- **Northstar** — The account needs a bridge inspection proposal. Contact is waiting for the survey.\n").unwrap();
    fs::write(r.wiki.join("pages/queue.md"), format!("# Billing\n## Work history\nUnrelated prospect accounting.\n{}\nNorthstar was excluded from billing.\n", "No client activity was billed here.\n".repeat(80))).unwrap();
    let v = r.find("Northstar prospect");
    assert_eq!(v["hits"][0]["path"], "pages/releases.md");
    assert_eq!(v["hits"][0]["heading"], "Active leads");
    assert!(v["hits"][0]["excerpt"]
        .as_str()
        .unwrap()
        .contains("bridge inspection"));
    for hit in v["hits"].as_array().unwrap() {
        for term in hit["passage_terms"].as_array().unwrap() {
            assert!(hit["excerpt"]
                .as_str()
                .unwrap()
                .to_lowercase()
                .contains(term.as_str().unwrap()));
        }
    }
}

#[test]
fn long_line_returns_the_match_instead_of_the_first_six_hundred_characters() {
    let r = Repo::new();
    fs::write(r.wiki.join("pages/releases.md"), format!("# Release workflow\n## Details\n{}The aurora circuit needs inspection before use. {}\n", "Unrelated background. ".repeat(90), "More background. ".repeat(90))).unwrap();
    let v = r.find("aurora circuit");
    let h = &v["hits"][0];
    assert!(h["excerpt"]
        .as_str()
        .unwrap()
        .contains("aurora circuit needs inspection"));
    assert_eq!(h["line_start"], 3);
    assert_eq!(h["line_end"], 3);
    assert_eq!(h["excerpt_truncated"], true);
    assert!(h["excerpt"].as_str().unwrap().chars().count() <= 600);
}

#[test]
fn bounded_windows_handle_unicode_and_start_near_the_matching_record() {
    let r = Repo::new();
    let background = "旧資料には現在の状態は記載されていません。 ".repeat(80);
    fs::write(r.wiki.join("pages/releases.md"), format!("# Release workflow\n## Records\n{background}\n- **Aurora** — The circuit inspection is waiting on a permit.\n")).unwrap();
    let v = r.find("aurora circuit");
    let h = &v["hits"][0];
    assert!(h["excerpt"].as_str().unwrap().starts_with("- **Aurora**"));
    assert_eq!(h["line_start"], 4);
    assert_eq!(h["line_end"], 4);
    assert_eq!(h["passage_terms"], json!(["aurora", "circuit"]));
}

#[test]
fn simple_plural_queries_find_the_same_passage_without_matching_substrings() {
    let r = Repo::new();
    fs::write(r.wiki.join("pages/releases.md"), "# Inspection records\n## Circuits\n- **Aurora** — The inspection needs permits and diagrams.\n").unwrap();
    for query in ["aurora inspection permit", "aurora inspections permits"] {
        let v = r.find(query);
        assert_eq!(v["hits"][0]["path"], "pages/releases.md");
        assert!(v["hits"][0]["excerpt"].as_str().unwrap().contains("Aurora"));
    }
    r.cmd()
        .args(["find", "auror", "--no-telemetry"])
        .assert()
        .code(3);
}

#[test]
fn scattered_terms_do_not_claim_complete_local_coverage() {
    let r = Repo::new();
    fs::write(
        r.wiki.join("pages/releases.md"),
        format!(
            "# Records\nAster\n{}\nBorealis\n",
            "Unrelated material. ".repeat(120)
        ),
    )
    .unwrap();
    let v = r.find("aster borealis");
    let h = &v["hits"][0];
    assert_eq!(h["passage_terms"].as_array().unwrap().len(), 1);
    assert_eq!(h["partial_match"], true);
}

#[test]
fn alias_only_long_section_keeps_its_intro_not_a_short_tail() {
    let r = Repo::new();
    fs::write(r.wiki.join("pages/releases.md"), format!("# Release workflow\n## Permission\nStart here: a human must authorize the action.\n{}\nUnrelated tail.\n", "Background information without any query words. ".repeat(100))).unwrap();
    let h = &r.find("release authority")["hits"][0];
    assert_eq!(h["heading"], "Permission");
    // 'release' is in the page title, but neither query term is in the section.
    assert!(h["passage_terms"].as_array().unwrap().is_empty());
    assert!(h["excerpt"].as_str().unwrap().contains("Start here:"));
    assert_eq!(h["line_start"], 2);
}

#[test]
fn many_short_lines_still_reach_a_late_record() {
    let r = Repo::new();
    fs::write(
        r.wiki.join("pages/releases.md"),
        format!(
            "# Record\n{}\n- **Aurora** — Circuit inspection awaits a permit.\n",
            "x\n".repeat(250_000)
        ),
    )
    .unwrap();
    let h = &r.find("aurora circuit")["hits"][0];
    assert!(h["excerpt"]
        .as_str()
        .unwrap()
        .contains("Circuit inspection awaits a permit"));
    assert!(h["excerpt"].as_str().unwrap().chars().count() <= 600);
}

#[test]
fn snapshot_changes_and_unlogged_searches_leave_wiki_untouched() {
    let r = Repo::new();
    let before = fs::read(r.wiki.join("pages/releases.md")).unwrap();
    let a = r.find("shipping");
    assert_eq!(fs::read(r.wiki.join("pages/releases.md")).unwrap(), before);
    assert!(!r.log().exists());
    fs::write(
        r.wiki.join("pages/releases.md"),
        "# Shipping\nStatus: superseded\n",
    )
    .unwrap();
    let b = r.find("shipping");
    assert_ne!(
        a["snapshot"]["corpus_sha256"],
        b["snapshot"]["corpus_sha256"]
    );
    assert_ne!(a["hits"][0]["digest"], b["hits"][0]["digest"]);
    assert!(b["hits"][0]["context"]
        .as_str()
        .unwrap()
        .contains("superseded"));
}

#[test]
fn empty_report_does_not_create_directory_and_prime_teaches_feedback() {
    let r = Repo::new();
    r.cmd()
        .args(["telemetry", "--telemetry-dir"])
        .arg(r.log())
        .assert()
        .success();
    assert!(!r.log().exists());
    let out = r.cmd().arg("prime").output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("trk find"));
    assert!(text.contains("trk feedback"));
}
#[test]
fn binary_pages_are_excluded_but_large_and_unlinked_pages_are_not() {
    let r = Repo::new();
    fs::write(
        r.wiki.join("pages/releases.md"),
        "x".repeat(1024 * 1024 + 1) + "\nzebra\n",
    )
    .unwrap();
    fs::write(r.wiki.join("pages/queue.md"), [0xff, 0xfe]).unwrap();
    fs::write(r.wiki.join("pages/unlinked.md"), "zebra crossing").unwrap();
    let v = r.find("zebra");
    assert_eq!(v["status"], "partial");
    assert_eq!(v["coverage"]["pages_read"], 2);
    assert_eq!(v["coverage"]["excluded"], 1);
    assert_eq!(
        v["warnings"],
        json!(["1 files or folders not searched: pages/queue.md: not UTF-8"])
    );
    assert_eq!(paths(&v), ["pages/unlinked.md", "pages/releases.md"]);
}
/// An index.md of at least `bytes`, whose only useful route is its last line.
/// The filler repeats one remote link, which is not a search target.
fn padded_index(bytes: usize) -> String {
    let filler =
        "- **filler phrase / another filler phrase** — [Elsewhere](https://example.com/)\n";
    let route = "- **zebra crossing** — [Release](pages/releases.md#permission)\n";
    let mut index = String::new();
    while index.len() + route.len() < bytes {
        // Stay below the separate cap on links in one navigation file.
        index.push_str(if index.len() < 400_000 {
            filler
        } else {
            "- filler without a link\n"
        });
    }
    index + route
}
#[test]
fn large_index_still_routes() {
    let r = Repo::new();
    let index = padded_index(1_500_000);
    assert!(index.len() >= 1_500_000);
    fs::write(r.wiki.join("index.md"), &index).unwrap();
    // The phrase appears in no page, so only the last index line can match it.
    let v = r.find("zebra crossing");
    assert_eq!(v["status"], "ok");
    assert_eq!(v["warnings"], json!([]));
    assert_eq!(v["hits"][0]["path"], "pages/releases.md");
    assert_eq!(v["hits"][0]["anchor"], "permission");
    assert_eq!(
        v["hits"][0]["navigation"],
        format!("index.md:{}", index.lines().count())
    );
}
#[test]
fn pages_have_no_limit_of_their_own_even_when_named_like_navigation() {
    let r = Repo::new();
    let page = |bytes: usize| format!("# Zebra\n{}", "x".repeat(bytes - "# Zebra\n".len()));
    fs::write(
        r.wiki.join("toc.md"),
        "- [Queue](pages/queue.md)\n- [Nested](pages/index.md)\n",
    )
    .unwrap();
    fs::write(r.wiki.join("pages/queue.md"), page(1024 * 1024)).unwrap();
    fs::write(r.wiki.join("pages/index.md"), page(5 * 1024 * 1024)).unwrap();
    let v = r.find("zebra");
    assert_eq!(v["status"], "ok");
    assert_eq!(v["coverage"]["excluded"], 0);
    let mut found = paths(&v);
    found.sort();
    assert_eq!(found, ["pages/index.md", "pages/queue.md"]);
}
#[test]
fn oversized_navigation_says_routing_is_lost() {
    let limit = 4 * 1024 * 1024;
    let r = Repo::new();
    let mut index = padded_index(limit - 1000);
    index.push_str(&"x".repeat(limit - index.len()));
    fs::write(r.wiki.join("index.md"), &index).unwrap();
    assert_eq!(r.find("zebra crossing")["warnings"], json!([]));

    index.push('x');
    fs::write(r.wiki.join("index.md"), &index).unwrap();
    let v = r.find("zebra crossing");
    assert_eq!(v["status"], "partial");
    assert_eq!(v["hits"], json!([]));
    let lost = "ALL index.md ROUTING IS LOST: index.md was not read (4194305 bytes is over the 4194304-byte limit)";
    assert!(v["warnings"][0].as_str().unwrap().starts_with(lost));
    // Pages are still found, and the warning fits the smallest text output.
    let out = r
        .cmd()
        .args(["find", "shipping", "--max-chars", "1024", "--no-telemetry"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8(out.stdout)
        .unwrap()
        .contains(&format!("Warning: {lost}")));
    assert_eq!(r.find("shipping")["hits"][0]["path"], "pages/releases.md");

    // Losing both files loses their phrases, not the pages.
    fs::write(r.wiki.join("toc.md"), &index).unwrap();
    let v = r.find("shipping");
    assert_eq!(v["status"], "partial");
    assert_eq!(v["hits"][0]["path"], "pages/releases.md");
    assert!(v["warnings"][1].as_str().unwrap().starts_with(
        "ALL toc.md ROUTING IS LOST: toc.md was not read (4194305 bytes is over the 4194304-byte limit)"
    ));
}
#[test]
fn too_many_navigation_links_says_routing_is_partly_lost() {
    let r = Repo::new();
    let route = "- **zebra crossing** — [Release](pages/releases.md)\n";
    let filler = "- [Elsewhere](https://example.com/)\n";
    fs::write(r.wiki.join("index.md"), filler.repeat(9_999) + route).unwrap();
    let v = r.find("zebra crossing");
    assert_eq!(v["warnings"], json!([]));
    assert_eq!(v["hits"][0]["path"], "pages/releases.md");
    fs::write(r.wiki.join("index.md"), filler.repeat(10_000) + route).unwrap();
    let v = r.find("zebra crossing");
    assert_eq!(v["status"], "partial");
    assert_eq!(v["hits"], json!([]));
    assert_eq!(
        v["warnings"][0],
        "PART OF index.md ROUTING IS LOST: links after the first 10000 were not searched"
    );
}
#[test]
fn reference_links_spaces_unicode_and_controls_are_handled() {
    let r = Repo::new();
    fs::write(
        r.wiki.join("café notes.md"),
        "# Café notes\nCrème brûlée query.\n\u{1b}[31m literal terminal control\n",
    )
    .unwrap();
    fs::write(
        r.wiki.join("toc.md"),
        "[Café][ref]\n\n[ref]: <café notes.md>\n",
    )
    .unwrap();
    let v = r.find("crème");
    assert_eq!(v["hits"][0]["path"], "café notes.md");
    let out = r.cmd().args(["find", "crème"]).output().unwrap();
    assert!(!out.stdout.contains(&27));
}
#[test]
fn subdirectory_and_orphan_modes_use_same_discovery() {
    let r = Repo::new();
    let out = r
        .cmd()
        .current_dir(r.wiki.join("pages"))
        .args(["find", "shipping", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    fs::rename(&r.wiki, r.root.join(".trapper_keeper")).unwrap();
    fs::write(
        r.root.join(".trapperkeeper.json"),
        "{\"version\":1,\"mode\":\"orphan\"}",
    )
    .unwrap();
    let v = r.find("shipping");
    assert!(v["wiki_root"]
        .as_str()
        .unwrap()
        .ends_with(".trapper_keeper"));
}
#[test]
fn telemetry_records_success_miss_and_failure_without_raw_text() {
    let r = Repo::new();
    let dir = r.log();
    for q in ["shipping", "unknown-private-query"] {
        let _ = r
            .cmd()
            .args(["find", q, "--json", "--telemetry-dir"])
            .arg(&dir)
            .output()
            .unwrap();
    }
    fs::remove_file(r.root.join(".trapperkeeper.json")).unwrap();
    r.cmd()
        .args(["find", "shipping", "--json", "--telemetry-dir"])
        .arg(&dir)
        .assert()
        .code(1);
    let entries = logs(&dir);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["status"], "ok");
    assert_eq!(entries[1]["status"], "no_match");
    assert_eq!(entries[2]["status"], "unavailable");
    for e in &entries {
        assert!(e.get("query").is_none());
        assert!(e.get("query_sha256").is_some());
        assert!(!e.to_string().contains("Shipping requires"));
    }
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for f in fs::read_dir(&dir).unwrap() {
        assert_eq!(
            f.unwrap().metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
#[test]
fn explicit_query_logging_attribution_feedback_and_summary() {
    let r = Repo::new();
    let dir = r.log();
    r.cmd()
        .args(["find", "shipping", "--telemetry-dir"])
        .arg(&dir)
        .args(["--log-query", "--actor", "peer-a", "--episode", "episode-1"])
        .assert()
        .success();
    let entries = logs(&dir);
    assert_eq!(entries[0]["query"], "shipping");
    assert_eq!(entries[0]["attribution"]["actor"], "peer-a");
    let id = entries[0]["search_id"].as_str().unwrap();
    for outcome in ["irrelevant", "useful"] {
        r.cmd()
            .args([
                "feedback",
                id,
                "--outcome",
                outcome,
                "--rank",
                "1",
                "--telemetry-dir",
            ])
            .arg(&dir)
            .assert()
            .success();
    }
    r.cmd()
        .args([
            "feedback",
            id,
            "--outcome",
            "useful",
            "--rank",
            "10",
            "--telemetry-dir",
        ])
        .arg(&dir)
        .assert()
        .failure();
    let out = r
        .cmd()
        .args(["telemetry", "--telemetry-dir"])
        .arg(&dir)
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["searches"], 1);
    assert_eq!(v["searches_with_feedback"], 1);
    assert_eq!(v["latest_feedback"]["useful"], 1);
    assert!(v["latest_feedback"].get("irrelevant").is_none());
}
#[test]
fn telemetry_failure_is_visible_but_does_not_break_retrieval() {
    let r = Repo::new();
    let dir = r.log();
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    let out = r
        .cmd()
        .args(["find", "shipping", "--json", "--telemetry-dir"])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["telemetry"], "failed");
    assert!(String::from_utf8_lossy(&out.stderr).contains("not recorded"));
}
#[test]
fn telemetry_opt_out_overrides_config_and_symlink_log_is_refused() {
    let r = Repo::new();
    let dir = r.log();
    r.cmd()
        .env("TRK_TELEMETRY_DIR", &dir)
        .args(["find", "shipping", "--no-telemetry"])
        .assert()
        .success();
    assert!(!dir.exists());
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let day = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 86400;
    let outside = r.root.join("outside-log");
    fs::write(&outside, "preserve").unwrap();
    symlink(&outside, dir.join(format!("events-{day}.jsonl"))).unwrap();
    let out = r
        .cmd()
        .args(["find", "shipping", "--json", "--telemetry-dir"])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["telemetry"], "failed");
    assert_eq!(fs::read_to_string(outside).unwrap(), "preserve");
}

#[test]
fn configured_wiki_cannot_escape_repository() {
    let r = Repo::new();
    let outside = r._tmp.path().join("outside-wiki");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("index.md"), "[Secret](secret.md)\n").unwrap();
    fs::write(outside.join("toc.md"), "").unwrap();
    fs::write(outside.join("secret.md"), "# PRIVATE_SENTINEL\n").unwrap();
    symlink(&outside, r.root.join("escaped")).unwrap();
    for path in [
        outside.to_string_lossy().as_ref(),
        "../outside-wiki",
        "escaped",
        "../repo/wiki",
    ] {
        fs::write(
            r.root.join(".trapperkeeper.json"),
            json!({"version":1,"mode":"in-tree","path":path}).to_string(),
        )
        .unwrap();
        let out = r
            .cmd()
            .args(["find", "PRIVATE_SENTINEL", "--json", "--no-telemetry"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "path: {path}");
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["status"], "unavailable");
        assert!(!v.to_string().contains("PRIVATE_SENTINEL"));
    }
    fs::write(
        r.root.join(".trapperkeeper.json"),
        json!({"version":1,"mode":"orphan"}).to_string(),
    )
    .unwrap();
    symlink(&outside, r.root.join(".trapper_keeper")).unwrap();
    r.cmd().args(["find", "secret", "--json"]).assert().code(1);
    symlink(&r.wiki, r.root.join("inside")).unwrap();
    fs::write(
        r.root.join(".trapperkeeper.json"),
        json!({"version":1,"mode":"in-tree","path":"inside"}).to_string(),
    )
    .unwrap();
    assert_eq!(r.find("shipping")["status"], "ok");
}

#[test]
fn telemetry_never_creates_logs_inside_a_repository() {
    let r = Repo::new();
    let other = r._tmp.path().join("other-repo");
    assert!(Process::new("git")
        .args(["init", "-q"])
        .arg(&other)
        .status()
        .unwrap()
        .success());
    let bare = r._tmp.path().join("bare-repo");
    assert!(Process::new("git")
        .args(["init", "--bare", "-q"])
        .arg(&bare)
        .status()
        .unwrap()
        .success());
    let worktree = r._tmp.path().join("linked-worktree");
    fs::create_dir(&worktree).unwrap();
    fs::write(worktree.join(".git"), "gitdir: elsewhere\n").unwrap();
    for parent in [
        &r.root,
        &r.wiki,
        &r.root.join(".git"),
        &other,
        &bare,
        &worktree,
    ] {
        let dir = parent.join("private-events");
        let out = r
            .cmd()
            .args(["find", "shipping", "--json", "--telemetry-dir"])
            .arg(&dir)
            .output()
            .unwrap();
        assert!(out.status.success());
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["telemetry"], "failed", "{}", dir.display());
        assert!(!dir.exists());
        r.cmd()
            .args(["telemetry", "--telemetry-dir"])
            .arg(&dir)
            .assert()
            .failure();
    }
}

#[test]
fn telemetry_uninspectable_paths_are_errors_not_empty_reports() {
    let r = Repo::new();
    let dangling = r._tmp.path().join("dangling");
    symlink(r._tmp.path().join("does-not-exist"), &dangling).unwrap();
    let linked = r._tmp.path().join("linked-parent");
    symlink(&r.root, &linked).unwrap();
    for path in [
        dangling,
        linked.join("events"),
        PathBuf::from("relative-missing"),
    ] {
        r.cmd()
            .args(["telemetry", "--telemetry-dir"])
            .arg(&path)
            .assert()
            .failure();
        let out = r
            .cmd()
            .args(["find", "shipping", "--json", "--telemetry-dir"])
            .arg(&path)
            .output()
            .unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["telemetry"], "failed");
    }
    let private = r.log();
    fs::create_dir(&private).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o0)).unwrap();
    let out = r
        .cmd()
        .args(["telemetry", "--telemetry-dir"])
        .arg(private.join("events"))
        .output()
        .unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    if Process::new("id").arg("-u").output().unwrap().stdout != b"0\n" {
        assert!(!out.status.success());
    }
}

#[test]
fn empty_git_folder_in_parent_is_not_a_repository() {
    let r = Repo::new();
    fs::create_dir(r._tmp.path().join(".git")).unwrap();
    let out = r
        .cmd()
        .args(["find", "shipping", "--json", "--telemetry-dir"])
        .arg(r.log())
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["telemetry"], "enabled");
    r.cmd()
        .args(["telemetry", "--telemetry-dir"])
        .arg(r.log())
        .assert()
        .success();
    assert_eq!(logs(&r.log()).len(), 1);
}

/// A wiki with no index.md or toc.md and only the given pages.
fn bare(pages: &[(&str, &str)]) -> Repo {
    let r = Repo::new();
    for old in ["index.md", "toc.md", "pages/releases.md", "pages/queue.md"] {
        fs::remove_file(r.wiki.join(old)).unwrap();
    }
    for (path, text) in pages {
        let path = r.wiki.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    r
}

#[test]
fn every_page_is_found_without_navigation_at_any_depth() {
    let r = bare(&[
        ("root-page.md", "# Tides\nThe harbour gauge.\n"),
        ("pages/deep/er/nested.md", "# Moorings\nThe harbour wall.\n"),
        ("sources/survey.md", "# Survey\nThe harbour depth.\n"),
        (".hidden/private.md", "# Hidden\nThe harbour secret.\n"),
        ("notes.txt", "The harbour text.\n"),
    ]);
    let v = r.find("harbour");
    assert_eq!(v["status"], "ok");
    assert_eq!(v["warnings"], json!([]));
    assert_eq!(v["coverage"]["candidates"], 3);
    assert_eq!(v["hits"][0]["navigation"], "");
    let mut found = paths(&v);
    // Raw source material is a record, not a current page.
    assert_eq!(found[2], "sources/survey.md");
    found.sort();
    assert_eq!(
        found,
        [
            "pages/deep/er/nested.md",
            "root-page.md",
            "sources/survey.md"
        ]
    );
    let text = r
        .cmd()
        .args(["find", "harbour", "--no-telemetry"])
        .output()
        .unwrap();
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("kind: history; terms:"));
    assert!(!text.contains("via "));
}

#[test]
fn an_index_entry_still_helps_and_unlinked_pages_are_searched_too() {
    let r = Repo::new();
    fs::write(
        r.wiki.join("pages/unlinked.md"),
        "# Harbour\nShipping lanes and release buoys.\n",
    )
    .unwrap();
    assert_eq!(r.find("buoys")["hits"][0]["path"], "pages/unlinked.md");
    let v = r.find("release authority");
    assert_eq!(v["hits"][0]["path"], "pages/releases.md");
    assert_eq!(v["hits"][0]["navigation"], "index.md:1");
}

#[test]
fn page_kind_ranks_current_first_then_history_then_diary() {
    let body = "The valve pressure is checked by hand.\n";
    let page = |kind: &str| format!("# Boiler\n{kind}\n\n## Valve pressure\n{body}");
    let r = bare(&[
        ("pages/a.md", &page("Page kind: diary")),
        ("pages/b.md", &page("- **Page kind:** History (see c.md)")),
        ("pages/c.md", &page("page kind: current")),
    ]);
    let v = r.find("boiler valve pressure checked");
    assert_eq!(paths(&v), ["pages/c.md", "pages/b.md", "pages/a.md"]);
    let kinds: Vec<_> = v["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["current", "history", "diary"]);
    // A heading that is the exact query does not lift an older record either.
    assert_eq!(
        paths(&r.find("valve pressure")),
        ["pages/c.md", "pages/b.md", "pages/a.md"]
    );
    // Asking about the past removes the difference; ties go by path.
    assert_eq!(
        paths(&r.find("earlier boiler valve pressure")),
        ["pages/a.md", "pages/b.md", "pages/c.md"]
    );
}

#[test]
fn history_with_the_better_answer_can_still_win() {
    let r = bare(&[
        (
            "pages/pump-history.md",
            "# Pump history\n## Impeller swap\nThe bronze impeller cracked in transit.\n",
        ),
        ("pages/paint.md", "# Paint\nBronze is one of the colours.\n"),
    ]);
    let v = r.find("bronze impeller cracked");
    assert_eq!(v["hits"][0]["path"], "pages/pump-history.md");
    assert_eq!(v["hits"][0]["kind"], "history");
}

#[test]
fn page_kind_is_guessed_from_names_headings_and_status() {
    let entry = "The cooling fan was replaced.\n";
    let dated = format!("# Fan ledger\n## 2026-01-02 fan\n{entry}## 2026-01-03 fan\nQuiet.\n");
    let r = bare(&[
        ("log.md", entry),
        ("pages/fan-history.md", entry),
        ("pages/fan-ledger.md", &dated),
        ("pages/quoted.md", &format!("# Draft\n\n> **Superseded** by another page.\n\n{entry}")),
        ("pages/status.md", &format!("# Plan\nOwner: nobody\n**Status:** archived\n\n{entry}")),
        // None of these is a record of the past.
        ("pages/event-log.md", &format!("# Event log\n## Format\n{entry}")),
        ("pages/linked.md", &format!("# Fan\n**Related:** [history](fan-history.md)\nStatus: current; superseded notes are in fan-history.md\n{entry}")),
        ("pages/marked-history.md", &format!("# Undo history\nPage kind: current\n{entry}")),
    ]);
    let out = r
        .cmd()
        .args(["find", "cooling fan replaced", "--json", "--no-telemetry"])
        .args(["--limit", "10", "--max-chars", "12000"])
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let mut kinds: Vec<_> = v["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| (h["path"].as_str().unwrap(), h["kind"].as_str().unwrap()))
        .collect();
    kinds.sort();
    assert_eq!(
        kinds,
        [
            ("log.md", "diary"),
            ("pages/event-log.md", "current"),
            ("pages/fan-history.md", "history"),
            ("pages/fan-ledger.md", "diary"),
            ("pages/linked.md", "current"),
            ("pages/marked-history.md", "current"),
            ("pages/quoted.md", "history"),
            ("pages/status.md", "history"),
        ]
    );
}

#[test]
fn also_called_names_are_strong_search_words() {
    let r = bare(&[
        ("pages/ferry.md", "# Ferry timetable\n**Also called:** the big boat, E_NO_BERTH / slipway plan; \"cannot dock: no berth\"\n\n## Winter\nTwo sailings a day.\n"),
        ("pages/toys.md", "# Toys\nA big toy boat and a slipway for the bath.\n"),
        ("pages/other.md", "# Other\n## Notes\nAlso called: harbour lantern\n"),
    ]);
    for (query, exact) in [
        ("the big boat", true),
        ("slipway plan", true),
        ("e_no_berth", true),
        ("cannot dock: no berth", true),
        ("big slipway boat", false),
    ] {
        let v = r.find(query);
        assert_eq!(v["hits"][0]["path"], "pages/ferry.md", "{query}");
        assert_eq!(v["hits"][0]["exact_match"], exact, "{query}");
    }
    // Under a subheading, or in an example, the line is ordinary text.
    assert_eq!(
        r.find("harbour lantern")["hits"][0]["exact_match"],
        json!(false)
    );
    fs::write(
        r.wiki.join("pages/other.md"),
        "# Other\n```\nPage kind: diary\nAlso called: harbour lantern\n```\n",
    )
    .unwrap();
    let v = r.find("harbour lantern");
    assert_eq!(v["hits"][0]["exact_match"], json!(false));
    assert_eq!(v["hits"][0]["kind"], "current");
}

#[test]
fn a_page_of_several_mebibytes_is_searched_to_its_end() {
    let entry = "## 2026-01-02 routine\nNothing to report from the workshop today.\n";
    let text = format!(
        "# Workshop ledger\n{}## 2026-01-03 kiln\nThe kiln thermocouple failed.\n",
        entry.repeat(3 * 1024 * 1024 / entry.len() + 1)
    );
    let r = bare(&[("pages/workshop-ledger.md", &text)]);
    let v = r.find("kiln thermocouple");
    assert_eq!(v["status"], "ok");
    assert_eq!(v["hits"][0]["heading"], "2026-01-03 kiln");
    assert_eq!(v["hits"][0]["kind"], "diary");
}

#[test]
fn a_wiki_over_the_total_limit_leaves_out_its_largest_files_and_names_them() {
    let r = bare(&[
        ("pages/a-small.md", "# Small\nThe kiln door.\n"),
        ("pages/z-small.md", "# Small too\nThe kiln shelf.\n"),
        ("sources/raw.md", "# Raw\nThe kiln invoice.\n"),
    ]);
    // Sparse files: large to a reader, but not on the disk.
    for (name, mebibytes) in [("pages/huge.md", 40), ("pages/larger.md", 41)] {
        let file = fs::File::create(r.wiki.join(name)).unwrap();
        file.set_len(mebibytes * 1024 * 1024).unwrap();
    }
    let v = r.find("kiln");
    assert_eq!(v["status"], "partial");
    assert_eq!(v["coverage"]["candidates"], 5);
    assert_eq!(v["coverage"]["pages_read"], 4);
    assert_eq!(
        v["warnings"],
        json!([
            "1 files or folders not searched: pages/larger.md: over the 67108864-byte total limit"
        ])
    );
    assert_eq!(v["hits"].as_array().unwrap().len(), 3);
}

#[test]
fn unreadable_places_are_reported_not_skipped_silently() {
    let r = Repo::new();
    let outside = r._tmp.path().join("elsewhere");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret.md"), "# PRIVATE_SENTINEL\n").unwrap();
    symlink(&outside, r.wiki.join("linked-folder")).unwrap();
    symlink(outside.join("secret.md"), r.wiki.join("linked.md")).unwrap();
    fs::write(r.wiki.join("index.md"), "- [Gone](pages/gone.md)\n").unwrap();
    let v = r.find("PRIVATE_SENTINEL");
    assert_eq!(v["hits"], json!([]));
    assert_eq!(v["status"], "partial");
    assert_eq!(v["coverage"]["excluded"], 3);
    let warning = v["warnings"][0].as_str().unwrap();
    for name in ["linked-folder/", "linked.md", "pages/gone.md"] {
        assert!(warning.contains(name), "{warning}");
    }
}

#[test]
fn a_contraction_or_possessive_searches_for_its_word_only() {
    let r = bare(&[
        ("pages/a.md", "# Grades\nSize S, then T, then M.\n"),
        ("pages/b.md", "# Orders\nThe foreman’s open orders.\n"),
    ]);
    for query in [
        "what's open",
        "foreman's orders",
        "foreman orders",
        "what’s open",
    ] {
        assert_eq!(paths(&r.find(query)), ["pages/b.md"], "{query}");
    }
}

/// Runs a search that may end with any exit code.
fn attempt(r: &Repo, q: &str) -> (Option<i32>, Value) {
    let out = r
        .cmd()
        .args(["find", q, "--json", "--no-telemetry"])
        .args(["--limit", "10", "--max-chars", "12000"])
        .output()
        .unwrap();
    (
        out.status.code(),
        serde_json::from_slice(&out.stdout).unwrap(),
    )
}

#[test]
fn a_toc_entry_never_weakens_the_index_entry_for_the_same_page() {
    let r = Repo::new();
    let entry = |words: &str| format!("- [{words}](pages/queue.md)\n");
    let search = |index: &str, toc: &str| {
        fs::write(r.wiki.join("index.md"), index).unwrap();
        fs::write(r.wiki.join("toc.md"), toc).unwrap();
        r.find("stuck parcel backlog")["hits"][0].clone()
    };
    let index_only = search(&entry("stuck parcel"), "");
    let same_words = search(&entry("stuck parcel"), &entry("stuck parcel"));
    let more_words_in_toc = search(&entry("stuck parcel"), &entry("stuck parcel backlog list"));
    assert_eq!(index_only["navigation"], "index.md:1");
    assert_eq!(same_words["score"], index_only["score"]);
    assert_eq!(same_words["navigation"], "index.md:1");
    assert!(more_words_in_toc["score"].as_u64() > index_only["score"].as_u64());
    assert_eq!(more_words_in_toc["navigation"], "index.md:1");
}

#[test]
fn a_wiki_without_any_markdown_is_unavailable_not_a_miss() {
    let r = bare(&[]);
    let (code, v) = attempt(&r, "harbour");
    assert_eq!(code, Some(1));
    assert_eq!(v["status"], "unavailable");
    assert!(v["error"].as_str().unwrap().contains("no .md files"));
    fs::remove_dir_all(&r.wiki).unwrap();
    let (code, v) = attempt(&r, "harbour");
    assert_eq!(code, Some(1));
    assert_eq!(v["status"], "unavailable");
}

#[test]
fn a_page_is_only_guessed_to_be_history_on_clear_evidence() {
    let cases = [
        (
            "pages/order-history-screen.md",
            "# Order history screen\nText.",
            "current",
        ),
        (
            "pages/archive-format.md",
            "# Archive format\nText.",
            "current",
        ),
        ("pages/a.md", "# Undo history\nText.", "current"),
        (
            "pages/b.md",
            "# Orders\nArchived orders are kept for seven years.",
            "current",
        ),
        (
            "pages/c.md",
            "# Prices\nHistorical prices are loaded nightly.",
            "current",
        ),
        (
            "pages/d.md",
            "# States\nStatus values: archived, active, draft",
            "current",
        ),
        (
            "pages/e.md",
            "# States\nStatus: archived, active or draft",
            "current",
        ),
        (
            "pages/f.md",
            "# Libraries\nOutdated dependencies fail the build.",
            "current",
        ),
        (
            "pages/g.md",
            "# Notes\nHistory: written in spring.",
            "current",
        ),
        (
            "pages/h.md",
            "# Rules\nSuperseded clauses stay in the file.",
            "current",
        ),
        ("pages/pump-history.md", "# Pump\nText.", "history"),
        ("pages/pump-history-2025.md", "# Pump\nText.", "history"),
        ("pages/archive/pump.md", "# Pump\nText.", "history"),
        (
            "pages/i.md",
            "# Plan\n> **Historical snapshot** - not current.",
            "history",
        ),
        ("pages/j.md", "# Plan\nThis page is out of date.", "history"),
        (
            "pages/m.md",
            "# Plan\n**This page is history: the work is done.**",
            "history",
        ),
        (
            "pages/n.md",
            "# Plan\nThis page is history of art homework.",
            "current",
        ),
        (
            "pages/k.md",
            "# Plan\nOwner: nobody\n**Status (checked in May):** superseded",
            "history",
        ),
        (
            "pages/l.md",
            "# Plan\n*Archived source document — see the new plan.*",
            "history",
        ),
    ];
    for (path, text, kind) in cases {
        let r = bare(&[(path, &format!("{text}\n\n## Detail\nThe zebra crossing.\n"))]);
        let v = r.find("zebra crossing");
        assert_eq!(v["hits"][0]["kind"], kind, "{path}: {text}");
    }
}

#[test]
fn an_unknown_page_kind_is_reported_and_taken_as_current() {
    let page = |line: &str| format!("# Boiler\n{line}\n\n## Detail\nThe zebra crossing.\n");
    for line in [
        "Page kind : diary",
        "`Page kind: diary`",
        "**Page kind** : Diary.",
    ] {
        let r = bare(&[("pages/boiler.md", &page(line))]);
        let v = r.find("zebra");
        assert_eq!(v["hits"][0]["kind"], "diary", "{line}");
        assert_eq!(v["warnings"], json!([]), "{line}");
    }
    let r = bare(&[("pages/boiler-history.md", &page("Page kind: active"))]);
    let v = r.find("zebra");
    assert_eq!(v["hits"][0]["kind"], "current");
    assert_eq!(v["status"], "ok");
    assert_eq!(
        v["warnings"],
        json!(["unknown \"Page kind\", taken as current (use current, history or diary): pages/boiler-history.md"])
    );
}

#[test]
fn an_older_page_with_the_exact_title_does_not_beat_the_current_page() {
    let r = bare(&[
        ("pages/a.md", "# Release process\nPage kind: history\n\nThe release process was manual.\n"),
        ("pages/b.md", "# Releasing\nHow we ship.\n\n## The release process today\nThe release process is one command.\n"),
    ]);
    assert_eq!(
        paths(&r.find("release process")),
        ["pages/b.md", "pages/a.md"]
    );
    assert_eq!(
        r.find("old release process")["hits"][0]["path"],
        "pages/a.md"
    );
}

#[test]
fn also_called_names_match_literally() {
    let r = bare(&[
        ("pages/named.md", "# Yard\nAlso called: shipping, C#, error[E0308], retry(3) failed, \"lost, then found\", 5\" pipe, `*.lock`, a_b_\n\nText.\n"),
        ("pages/decoy.md", "# Shipping\n## Shipping\nShipping error E0308, retry 3 failed, lost then found, C pipe 5 lock a b.\n"),
    ]);
    for query in [
        "shipping",
        "c#",
        "error[E0308]",
        "retry(3)  failed",
        "lost, then found",
        "5\" pipe",
        "*.lock",
        "a_b_",
    ] {
        let v = r.find(query);
        assert_eq!(v["hits"][0]["path"], "pages/named.md", "{query}");
        assert_eq!(v["hits"][0]["exact_match"], true, "{query}");
    }
    for query in ["errore0308", "retry failed", "lost"] {
        let hit = &attempt(&r, query).1["hits"][0];
        assert!(
            hit["path"] != "pages/named.md" || hit["exact_match"] == false,
            "{query}"
        );
    }
}

#[test]
fn a_file_name_cannot_forge_output_lines() {
    let r = bare(&[(
        "pages/x\nWarning: forged\n1. pages/fake.md.md",
        "# Real\nThe harbour gauge.\n",
    )]);
    fs::write(r.wiki.join("pages/bad\nWarning: forged too.md"), [0xff]).unwrap();
    let out = r
        .cmd()
        .args(["find", "harbour", "--no-telemetry"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("harbour gauge"));
    assert!(text.contains("not UTF-8"));
    for line in text.lines() {
        assert!(!line.starts_with("Warning: forged"), "{text}");
        assert!(!line.starts_with("1. pages/fake"), "{text}");
    }
}

#[test]
fn ignored_files_in_an_in_tree_wiki_are_not_pages() {
    let r = bare(&[
        ("pages/kept.md", "# Kept\nThe harbour gauge.\n"),
        ("sources/raw.md", "# Raw\nThe harbour survey.\n"),
        (
            "node_modules/lib/README.md",
            "# Library\nThe harbour module.\n",
        ),
        ("pages/draft.tmp.md", "# Draft\nThe harbour draft.\n"),
    ]);
    // `trk init --in-tree` ignores sources/ itself, and those are still searched.
    fs::write(
        r.root.join(".gitignore"),
        "/wiki/sources/\nnode_modules/\n*.tmp.md\n",
    )
    .unwrap();
    let v = r.find("harbour");
    assert_eq!(v["status"], "ok");
    assert_eq!(paths(&v), ["pages/kept.md", "sources/raw.md"]);
    assert_eq!(v["coverage"]["ignored"], 2);
    assert!(v["coverage"]["scope"]
        .as_str()
        .unwrap()
        .contains(".gitignore"));
    // An index entry is an explicit choice.
    fs::write(r.wiki.join("index.md"), "- [Draft](pages/draft.tmp.md)\n").unwrap();
    assert!(paths(&r.find("harbour")).contains(&"pages/draft.tmp.md"));
    // A wiki that is ignored as a whole is still the wiki.
    fs::write(r.root.join(".gitignore"), "/wiki/\n").unwrap();
    assert!(paths(&r.find("harbour")).contains(&"pages/kept.md"));
}

#[test]
fn rejected_files_count_towards_the_total_limit() {
    let r = bare(&[("pages/good.md", "# Good\nThe kiln door.\n")]);
    for (name, mebibytes) in [("pages/bad-a.md", 33), ("pages/bad-b.md", 34)] {
        fs::write(r.wiki.join(name), [0xff]).unwrap();
        let file = fs::OpenOptions::new()
            .write(true)
            .open(r.wiki.join(name))
            .unwrap();
        file.set_len(mebibytes * 1024 * 1024).unwrap();
    }
    let v = r.find("kiln");
    assert_eq!(paths(&v), ["pages/good.md"]);
    assert_eq!(
        v["warnings"],
        json!(["2 files or folders not searched: pages/bad-a.md: not UTF-8; pages/bad-b.md: over the 67108864-byte total limit"])
    );
}

#[test]
fn a_diary_ranks_below_every_other_match_unless_the_past_is_asked_for() {
    let r = bare(&[
        (
            "log.md",
            "# Log\n## [2026-01-02] fix | Kiln door latch\nThe kiln door latch was replaced.\n",
        ),
        ("pages/notes.md", "# Notes\nSomebody left a kiln here.\n"),
        (
            "pages/kiln-history.md",
            "# Older notes\nThe kiln came by boat.\n",
        ),
    ]);
    assert_eq!(
        paths(&r.find("kiln door latch")),
        ["pages/notes.md", "pages/kiln-history.md", "log.md"]
    );
    assert_eq!(
        r.find("previous kiln door latch")["hits"][0]["path"],
        "log.md"
    );
    assert_eq!(paths(&r.find("latch replaced")), ["log.md"]);
}

#[test]
fn json_keeps_the_types_that_schema_version_1_readers_expect() {
    let r = bare(&[("pages/a.md", "# Tides\nThe harbour gauge.\n")]);
    let v = r.find("harbour");
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["hits"][0]["navigation"], "");
}

#[test]
fn long_names_of_excluded_files_do_not_use_up_a_small_budget() {
    let r = bare(&[("pages/good.md", "# Good\nThe kiln door.\n")]);
    for i in 0..3 {
        let name = format!("pages/{i}{}.md", "n".repeat(190));
        fs::write(r.wiki.join(name), [0xff]).unwrap();
    }
    r.cmd()
        .args(["find", "kiln", "--max-chars", "1024", "--no-telemetry"])
        .assert()
        .success();
}

#[test]
fn a_diary_that_holds_the_answer_is_not_buried_unless_it_is_the_root_log() {
    let entries = "## 2026-01-02 database\nWe chose postgres because backups are simple.\n\
                   ## 2026-01-03 colours\nNothing decided.\n";
    let notes = "# Notes\nPeople choose the tools they use, and chose lunch.\n";
    let r = bare(&[
        ("pages/decisions.md", &format!("# Decision log\n{entries}")),
        ("log.md", &format!("# Decision log\n{entries}")),
        ("pages/a.md", notes),
        ("pages/b.md", notes),
        (
            "pages/c.md",
            "# Meetings\nThe decision log is read aloud, says the decision log.\n",
        ),
    ]);
    let found = r.find("why we chose postgres for backups");
    assert_eq!(found["hits"][0]["path"], "pages/decisions.md");
    assert_eq!(found["hits"][0]["kind"], "diary");
    assert_eq!(
        paths(&attempt(&r, "why we chose postgres for backups").1).last(),
        Some(&"log.md")
    );
    // Its exact title is a name, but the root log stays last.
    let (_, v) = attempt(&r, "decision log");
    assert_eq!(paths(&v), ["pages/decisions.md", "pages/c.md", "log.md"]);
}

#[test]
fn ignored_pages_are_named_in_the_output_and_navigation_is_always_read() {
    let r = bare(&[
        ("pages/kept.md", "# Kept\nThe harbour gauge.\n"),
        ("pages/zebra.local.md", "# Zebra\nThe zebra crossing.\n"),
        ("pages/linked.md", "# Linked\nText.\n"),
    ]);
    let text = |q: &str, code: i32| {
        let out = r
            .cmd()
            .args(["find", q, "--no-telemetry"])
            .assert()
            .code(code);
        String::from_utf8(out.get_output().stdout.clone()).unwrap()
    };
    fs::write(r.root.join(".gitignore"), "*.local.md\n").unwrap();
    let shown = "1 ignored by Git (pages/zebra.local.md)";
    assert!(text("zebra", 3).contains(shown), "{}", text("zebra", 3));
    assert!(text("harbour", 0).contains(shown));
    let v = r.find("harbour");
    assert_eq!(v["coverage"]["ignored"], 1);
    assert_eq!(v["coverage"]["ignored_names"], "pages/zebra.local.md");

    // Nothing but ignored pages: say so instead of "no files".
    fs::write(r.root.join(".gitignore"), "/wiki/*\n").unwrap();
    let error = text("harbour", 1);
    assert!(error.contains("1 ignored by Git (pages)"), "{error}");

    // The index is read all the same, and brings in what it links to.
    fs::write(
        r.wiki.join("index.md"),
        "- **slipway plan** — [Linked](pages/linked.md)\n",
    )
    .unwrap();
    fs::write(
        r.wiki.join("toc.md"),
        "- [Kept](pages/kept.md) — tide tables\n",
    )
    .unwrap();
    assert_eq!(
        r.find("slipway plan")["hits"][0]["navigation"],
        "index.md:1"
    );
    assert_eq!(r.find("tide tables")["hits"][0]["navigation"], "toc.md:1");
    assert!(text("slipway plan", 0).contains("1 ignored by Git (pages)"));
}

#[test]
fn excluded_and_ignored_names_together_fit_a_small_budget() {
    let r = bare(&[("pages/good.md", "# Good\nThe kiln door.\n")]);
    for i in 0..4 {
        let long = "n".repeat(190);
        fs::write(r.wiki.join(format!("pages/{i}{long}.md")), [0xff]).unwrap();
        fs::write(r.wiki.join(format!("pages/{i}{long}.tmp.md")), "kiln").unwrap();
    }
    fs::write(r.root.join(".gitignore"), "*.tmp.md\n").unwrap();
    r.cmd()
        .args(["find", "kiln", "--max-chars", "1024", "--no-telemetry"])
        .assert()
        .success();
}

impl Repo {
    fn cache(&self) -> PathBuf {
        self.root.join(".git/trk-cache")
    }
    /// Searches with and without saved data, in both output formats, and checks
    /// that this makes no difference to the output or the exit code.
    fn same_with_and_without_cache(&self, context: &str) {
        for query in [
            "shipping release",
            "queue recovery",
            "zebra crossing",
            "harbour",
        ] {
            for format in [&[][..], &["--json"]] {
                let run = |options: &[&str]| {
                    let mut cmd = self.cmd();
                    cmd.args(["find", query, "--no-telemetry", "--limit", "10"]);
                    let out = cmd.args(format).args(options).output().unwrap();
                    let text = String::from_utf8(out.stdout).unwrap();
                    let id = match serde_json::from_str::<Value>(&text) {
                        Ok(v) => v["search_id"].as_str().unwrap().to_string(),
                        Err(_) => text.split(" | search ").nth(1).unwrap()[..24].to_string(),
                    };
                    let errors = String::from_utf8(out.stderr).unwrap();
                    (out.status.code(), text.replace(&id, "ID"), errors)
                };
                let expected = run(&["--no-cache"]);
                assert_eq!(expected.2, "", "{context}");
                assert_eq!(run(&[]), expected, "{context}: {query}");
                assert_eq!(run(&[]), expected, "{context}: {query} again");
            }
        }
    }
}

#[test]
fn saved_data_is_private_outside_git_status_and_optional() {
    let r = Repo::new();
    let status = |dir: &Path| {
        let args = ["status", "--porcelain", "--ignored", "-uall"];
        let out = Process::new("git").args(args).current_dir(dir).output();
        String::from_utf8(out.unwrap().stdout).unwrap()
    };
    let before = status(&r.root);
    r.cmd()
        .args(["find", "shipping", "--no-cache", "--no-telemetry"])
        .assert()
        .success();
    assert!(!r.cache().exists());
    r.find("shipping");
    assert_eq!(status(&r.root), before);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&r.cache()), 0o700);
    assert_eq!(mode(&r.cache().join("search")), 0o600);
    assert_eq!(fs::read_dir(r.cache()).unwrap().count(), 1);
    r.same_with_and_without_cache("new");
    fs::remove_dir_all(r.cache()).unwrap();
    r.same_with_and_without_cache("deleted");

    // An orphan-branch wiki is a worktree with a Git directory of its own.
    let git = |args: &[&str]| {
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        let mut cmd = Process::new("git");
        cmd.args(identity).args(args).current_dir(&r.root);
        assert!(cmd.output().unwrap().status.success(), "{args:?}");
    };
    git(&["commit", "-q", "--allow-empty", "-m", "start"]);
    git(&["worktree", "add", "-q", "-b", "wiki", ".trapper_keeper"]);
    fs::remove_file(r.root.join(".trapperkeeper.json")).unwrap();
    let config = "{\"version\":1,\"mode\":\"orphan\"}";
    fs::write(r.root.join(".trapperkeeper.json"), config).unwrap();
    let wiki = r.root.join(".trapper_keeper");
    fs::write(wiki.join("harbour.md"), "# Harbour\nTide tables.\n").unwrap();
    let before = status(&wiki);
    assert_eq!(r.find("harbour")["hits"][0]["path"], "harbour.md");
    assert_eq!(status(&wiki), before);
    let worktrees = fs::read_dir(r.root.join(".git/worktrees")).unwrap();
    let git_dirs: Vec<_> = worktrees.map(|e| e.unwrap().path()).collect();
    assert_eq!(git_dirs.len(), 1);
    assert!(git_dirs[0].join("trk-cache/search").exists());
}

#[test]
fn saved_data_follows_every_change_to_the_pages() {
    let r = Repo::new();
    r.same_with_and_without_cache("start");
    // Same size and same time as before: only the content tells them apart.
    let page = r.wiki.join("pages/queue.md");
    let old = fs::read_to_string(&page).unwrap();
    let modified = fs::metadata(&page).unwrap().modified().unwrap();
    let new = old.replace("Messages survive", "Harbours survive");
    assert_eq!(new.len(), old.len());
    fs::write(&page, new).unwrap();
    let file = fs::File::options().write(true).open(&page).unwrap();
    file.set_modified(modified).unwrap();
    let hit = &r.find("harbour")["hits"][0];
    assert!(hit["excerpt"].as_str().unwrap().contains("Harbours"));
    r.same_with_and_without_cache("edited");

    let moved = r.wiki.join("pages/zebra-crossing.md");
    fs::rename(&page, &moved).unwrap();
    assert_eq!(paths(&r.find("harbour")), ["pages/zebra-crossing.md"]);
    r.same_with_and_without_cache("renamed");
    // Two pages with the same content, and one with Windows line ends.
    fs::copy(&moved, &page).unwrap();
    let text = "# Harbour\r\n\r\nzebra\r\r\n## Release\r\nshipping\r\n";
    fs::write(r.wiki.join("windows.md"), text).unwrap();
    r.same_with_and_without_cache("added");
    fs::remove_file(&page).unwrap();
    fs::remove_file(&moved).unwrap();
    assert_eq!(paths(&r.find("harbour")), ["windows.md"]);
    r.same_with_and_without_cache("deleted");
}

#[test]
fn damaged_or_foreign_saved_data_is_not_used_or_followed() {
    let r = Repo::new();
    r.find("shipping");
    let file = r.cache().join("search");
    let good = fs::read(&file).unwrap();
    let outside = r._tmp.path().join("outside");
    fs::write(&outside, &good).unwrap();
    let private = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    private(&outside, 0o600);

    let mut damaged = vec![
        vec![],
        b"not a cache".to_vec(),
        good[..good.len() / 2].into(),
    ];
    for i in [0, 40, good.len() - 1] {
        let mut bytes = good.clone();
        bytes[i] ^= 1;
        damaged.push(bytes);
    }
    damaged.push([&good[..], b"more"].concat());
    for bytes in damaged {
        fs::write(&file, bytes).unwrap();
        r.same_with_and_without_cache("damaged");
        assert_eq!(fs::read(&file).unwrap(), good, "not repaired");
    }
    // Things in place of the file: replaced, never followed or waited for.
    let plant: [(&str, &dyn Fn()); 4] = [
        ("symlink", &|| symlink(&outside, &file).unwrap()),
        ("hard link", &|| fs::hard_link(&outside, &file).unwrap()),
        ("pipe", &|| {
            let status = Process::new("mkfifo").arg(&file).status();
            assert!(status.unwrap().success());
        }),
        ("readable by others", &|| {
            fs::write(&file, &good).unwrap();
            private(&file, 0o644);
        }),
    ];
    for (name, plant) in plant {
        fs::remove_file(&file).unwrap();
        plant();
        r.same_with_and_without_cache(name);
        let meta = fs::symlink_metadata(&file).unwrap();
        assert!(meta.is_file(), "{name}");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600, "{name}");
        assert_eq!(fs::read(&outside).unwrap(), good, "{name}");
    }
    // Left behind by a search that was stopped while writing.
    fs::remove_file(&file).unwrap();
    fs::write(r.cache().join("search.new"), "half").unwrap();
    r.same_with_and_without_cache("stopped");
    assert_eq!(fs::read_dir(r.cache()).unwrap().count(), 1);
}

#[test]
fn search_works_where_nothing_can_be_saved() {
    let r = Repo::new();
    let set = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    set(&r.root.join(".git"), 0o500);
    r.same_with_and_without_cache("read-only Git directory");
    set(&r.root.join(".git"), 0o700);
    r.find("shipping");
    for mode in [0o500, 0o000, 0o755] {
        fs::remove_file(r.cache().join("search")).ok();
        set(&r.cache(), mode);
        r.same_with_and_without_cache("folder permissions");
        set(&r.cache(), 0o700);
    }
    // Nothing is written through a link or over something else.
    let outside = r._tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    set(&outside, 0o700);
    fs::remove_dir_all(r.cache()).unwrap();
    symlink(&outside, r.cache()).unwrap();
    r.same_with_and_without_cache("symlinked folder");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    fs::remove_file(r.cache()).unwrap();
    fs::write(r.cache(), "mine").unwrap();
    r.same_with_and_without_cache("file in place of the folder");
    assert_eq!(fs::read_to_string(r.cache()).unwrap(), "mine");
    // Another search is writing, or was suspended while it did.
    fs::remove_file(r.cache()).unwrap();
    fs::create_dir(r.cache()).unwrap();
    set(&r.cache(), 0o700);
    let folder = fs::File::open(r.cache()).unwrap();
    folder.lock().unwrap();
    r.same_with_and_without_cache("locked");
    assert_eq!(fs::read_dir(r.cache()).unwrap().count(), 0);
}

#[test]
fn many_searches_at_once_see_current_pages_while_they_change() {
    let r = Repo::new();
    for i in 0..20 {
        let text = format!("# Berth {i}\n{}", "harbour wall and tide\n".repeat(200));
        fs::write(r.wiki.join(format!("pages/berth{i}.md")), text).unwrap();
    }
    let page = r.wiki.join("pages/tide.md");
    let write = |version: usize| {
        let new = r.root.join("new");
        fs::write(
            &new,
            format!("# Lighthouse\nversion{version} of the lamp\n"),
        )
        .unwrap();
        fs::rename(&new, &page).unwrap();
    };
    write(0);
    let written = std::sync::atomic::AtomicUsize::new(0);
    let order = std::sync::atomic::Ordering::SeqCst;
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                for _ in 0..12 {
                    let oldest = written.load(order);
                    let v = r.find("lighthouse lamp");
                    let newest = written.load(order) + 1;
                    // A page replaced while it is being read is left out, and
                    // the search says so.
                    let Some(excerpt) = v["hits"][0]["excerpt"].as_str() else {
                        assert_eq!(v["status"], "partial");
                        continue;
                    };
                    let version = excerpt.split("version").nth(1).unwrap();
                    let version: usize = version.split(' ').next().unwrap().parse().unwrap();
                    assert!((oldest..=newest).contains(&version), "stale: {version}");
                }
            });
        }
        for version in 1..60 {
            write(version);
            written.store(version, order);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
    r.same_with_and_without_cache("afterwards");
    assert_eq!(fs::read_dir(r.cache()).unwrap().count(), 1);
}
