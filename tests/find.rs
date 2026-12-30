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
    assert_eq!(v["hits"][0]["navigation"], Value::Null);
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
