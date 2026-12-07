//! D-1118: 読む op の宣言、引数 → nostaro argv、handler 経由の結果（偽 nostaro）。

use super::*;
use crate::read_render::tests::{get_doc, id, timeline_doc, ALICE};
use opencrab_gate_client::InvokeHandler;
use std::os::unix::fs::PermissionsExt as _;

fn declared(name: &str) -> Value {
    crate::ops::operation_declarations()
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == name)
        .unwrap_or_else(|| panic!("{name} must be declared"))
        .clone()
}

#[test]
fn every_read_operation_is_inline_read_only_and_open_to_every_caller() {
    for name in READ_OPERATIONS {
        let d = declared(name);
        assert_eq!(d["dispatch"], "inline", "{name}");
        assert_eq!(d["effect"], "read_only", "{name}");
        assert_eq!(d["callback_schema"], Value::Null, "{name}");
        assert_eq!(
            d["authorization"]["allowed_callers"],
            json!(["co_agent", "guest", "owner", "trusted"]),
            "{name}"
        );
        let description = d["description"].as_str().unwrap();
        assert!(description.contains("結果は同じターンで返る"), "{name}");
    }
    for name in [
        "read_author_notes",
        "read_timeline",
        "search_notes",
        "read_thread",
    ] {
        let description = declared(name)["description"].as_str().unwrap().to_string();
        assert!(description.contains("2,500 トークン"), "{name}");
        assert!(description.contains("next_cursor"), "{name}");
    }
    let props = |name: &str| declared(name)["input_schema"]["properties"].clone();
    assert_eq!(props("resolve")["ref"]["x-opencrab-short-ref"], true);
    assert_eq!(
        props("read_author_notes")["user"]["x-opencrab-short-ref"],
        true
    );
    assert_eq!(props("read_thread")["event"]["x-opencrab-short-ref"], true);
    for name in ["read_author_notes", "read_timeline", "search_notes"] {
        assert!(
            props(name)["limit"].is_object() && props(name)["cursor"].is_object(),
            "{name}"
        );
    }
    assert_eq!(
        declared("search_notes")["input_schema"]["required"],
        json!(["query"])
    );
    assert_eq!(
        declared("read_author_notes")["input_schema"]["required"],
        json!(["user"])
    );
}

fn argv(op: &str, payload: Value) -> Option<Vec<String>> {
    read_argv(op, &payload)
}

#[test]
fn arguments_map_to_nostaro_argv() {
    let npub = crate::refs::npub(ALICE);
    let page = |head: &[&str], tail: &[&str]| {
        let mut v: Vec<String> = head.iter().map(|s| s.to_string()).collect();
        v.extend(tail.iter().map(|s| s.to_string()));
        v.extend(["--with-names".to_string(), "--with-counts".to_string()]);
        v
    };
    assert_eq!(
        argv("read_author_notes", json!({"user": npub})).unwrap(),
        page(&["timeline", "--author", ALICE], &["--limit", "8"])
    );
    // u番号は core が hex へ解決して渡す。limit は最大 100、cursor は --until。
    assert_eq!(
        argv(
            "read_author_notes",
            json!({"user": ALICE, "limit": 500, "cursor": "1795998999"})
        )
        .unwrap(),
        page(
            &["timeline", "--author", ALICE],
            &["--limit", "100", "--until", "1795998999"]
        )
    );
    assert_eq!(
        argv("read_timeline", json!({"limit": 3})).unwrap(),
        page(&["timeline", "--follows-only"], &["--limit", "3"])
    );
    // 検索語は `--` の後ろで最後（`--` 以降は positional なので flag を置けない）。
    let mut search = page(&["search"], &["--limit", "8"]);
    search.extend(["--".to_string(), "-ねこ".to_string()]);
    assert_eq!(
        argv("search_notes", json!({"query": "-ねこ"})).unwrap(),
        search
    );
    for op in ["resolve", "read_thread", "search_notes"] {
        let payload = json!({"ref": id(7), "event": id(7), "query": "q"});
        let a = argv(op, payload).unwrap();
        let dash = a.iter().position(|x| x == "--").unwrap();
        assert_eq!(
            dash,
            a.len() - 2,
            "{op}: `--` の後ろは positional 1 つだけ: {a:?}"
        );
    }
    let note = crate::refs::note_id(&id(7));
    assert_eq!(
        argv(
            "read_thread",
            json!({"event": note, "depth": 99, "limit": 5})
        )
        .unwrap(),
        [
            "get",
            "--ancestors",
            "10",
            "--replies",
            "5",
            "--with-names",
            "--with-counts",
            "--",
            &id(7)
        ]
    );
    for reference in [
        format!("nostr:event:v1:default:{}", id(7)),
        note.clone(),
        format!("nostr:{note}"),
        id(7),
    ] {
        assert_eq!(
            argv("resolve", json!({"ref": reference})).unwrap(),
            [
                "get",
                "--with-refs",
                "--with-names",
                "--with-counts",
                "--",
                &id(7)
            ],
        );
    }
    assert_eq!(
        argv("resolve", json!({"ref": npub})).unwrap(),
        ["profile", "show", "-p", ALICE]
    );
}

#[test]
fn bad_arguments_never_reach_nostaro() {
    let note = crate::refs::note_id(&id(7));
    for (op, payload) in [
        ("read_author_notes", json!({})),
        ("read_author_notes", json!({"user": "u2"})),
        ("read_author_notes", json!({"user": note})),
        ("read_thread", json!({"event": crate::refs::npub(ALICE)})),
        ("read_thread", json!({"event": "e7"})),
        ("search_notes", json!({"query": "  "})),
        ("read_timeline", json!({"cursor": "page2"})),
        ("resolve", json!({"ref": "e7"})),
        ("resolve", json!({})),
    ] {
        assert_eq!(argv(op, payload.clone()), None, "{op} {payload}");
    }
}

/// `--out` の場所へ `body` を書き、argv を記録する偽 nostaro。
fn fake_nostaro(dir: &std::path::Path, body: &Value) -> (std::path::PathBuf, std::path::PathBuf) {
    let args = dir.join("args");
    let body_path = dir.join("body.json");
    std::fs::write(&body_path, body.to_string()).unwrap();
    let bin = dir.join("fake-nostaro");
    std::fs::write(
        &bin,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{args}'\nfor a in \"$@\"; do case \"$a\" in --out=*) cp '{body}' \"${{a#--out=}}\";; esac; done\n",
            args = args.display(),
            body = body_path.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    (bin, args)
}

fn recorded(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

#[tokio::test]
async fn read_timeline_runs_nostaro_and_returns_compact_text() {
    let _env = crate::ENV_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (bin, args) = fake_nostaro(dir.path(), &timeline_doc());
    let handler = NostrInvokeHandler::new(bin, dir.path().join("cfg.toml"), None, false);
    let InvokeOutcome::Ok(result) = handler
        .handle("c1", "b1", "read_timeline", &json!({"limit": 2}))
        .await
    else {
        panic!("read_timeline must succeed");
    };
    assert!(result["notes"].as_str().unwrap().starts_with("Alice ("));
    assert_eq!(result["next_cursor"], "1795998999");
    let argv = recorded(&args);
    // `--out` は subcommand より前（`--` の後ろに置くと positional として読まれる）。
    assert!(argv[2].starts_with("--out="), "{argv:?}");
    assert_eq!(argv[3], "--out-format=json");
    assert_eq!(&argv[4..6], ["timeline", "--follows-only"]);
    // 一時ファイルは残さない。
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("nostaro-read-"))
        .collect();
    assert!(leftovers.is_empty());
}

#[tokio::test]
async fn search_goes_to_the_search_relays() {
    let _env = crate::ENV_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (bin, args) = fake_nostaro(dir.path(), &json!({"count": 0, "events": []}));
    let handler = NostrInvokeHandler::new(bin, dir.path().join("cfg.toml"), None, false)
        .with_search_relays(&["wss://search.example".to_string()]);
    let out = handler
        .handle("c1", "b1", "search_notes", &json!({"query": "ねこ"}))
        .await;
    assert!(matches!(out, InvokeOutcome::Ok(ref v) if v["notes"] == "（投稿はありません）"));
    let argv = recorded(&args);
    assert_eq!(&argv[4..7], ["search", "--relay", "wss://search.example"]);
    assert_eq!(&argv[argv.len() - 2..], ["--", "ねこ"]);

    // 設定が無ければ --relay を付けない（config のリレーで探す）。
    let handler = NostrInvokeHandler::new(
        dir.path().join("fake-nostaro"),
        dir.path().join("cfg.toml"),
        None,
        false,
    );
    handler
        .handle("c1", "b1", "search_notes", &json!({"query": "ねこ"}))
        .await;
    assert!(!recorded(&args).iter().any(|a| a == "--relay"));
}

#[tokio::test]
async fn resolve_of_a_note1_returns_the_note_and_its_references() {
    let _env = crate::ENV_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (bin, _) = fake_nostaro(dir.path(), &get_doc());
    let handler = NostrInvokeHandler::new(bin, dir.path().join("cfg.toml"), None, false);
    let note = crate::refs::note_id(&id(1));
    let InvokeOutcome::Ok(result) = handler
        .handle("c1", "b1", "resolve", &json!({"ref": note}))
        .await
    else {
        panic!("resolve must succeed");
    };
    assert_eq!(result["reply_parent"], crate::refs::note_id(&id(3)));
    assert!(result["referenced"]
        .as_str()
        .unwrap()
        .contains("引用された投稿"));
}

#[tokio::test]
async fn reply_reaction_and_repost_take_note1_nevent1_and_hex() {
    let _env = crate::ENV_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (bin, args) = fake_nostaro(dir.path(), &json!({}));
    let handler = NostrInvokeHandler::new(bin, dir.path().join("cfg.toml"), None, false);
    let hex = id(9);
    let note = crate::refs::note_id(&hex);
    for event in [note.clone(), format!("nostr:{note}"), hex.clone()] {
        for (op, payload, want) in [
            (
                "reply",
                json!({"event": event, "text": "やあ"}),
                vec!["reply", "--", &hex, "やあ"],
            ),
            (
                "reaction",
                json!({"event": event}),
                vec!["react", "--", &hex],
            ),
            (
                "repost",
                json!({"event": event}),
                vec!["repost", "--", &hex],
            ),
        ] {
            let out = handler.handle("c1", "b1", op, &payload).await;
            assert!(matches!(out, InvokeOutcome::Ok(_)), "{op} {event}");
            assert_eq!(&recorded(&args)[2..], want.as_slice(), "{op} {event}");
        }
    }
    // npub は event ではない。
    let out = handler
        .handle(
            "c1",
            "b1",
            "reaction",
            &json!({"event": crate::refs::npub(ALICE)}),
        )
        .await;
    assert!(matches!(out, InvokeOutcome::Rejected));
}

#[tokio::test]
async fn a_failing_read_is_rejected_and_dry_run_echoes() {
    let handler = NostrInvokeHandler::new(
        "/nonexistent-nostaro".into(),
        "/nonexistent/cfg.toml".into(),
        None,
        false,
    );
    let out = handler
        .handle("c1", "b1", "read_timeline", &json!({}))
        .await;
    assert!(matches!(out, InvokeOutcome::Rejected));
    let dry = NostrInvokeHandler::new(
        "/nonexistent-nostaro".into(),
        "/nonexistent/cfg.toml".into(),
        None,
        true,
    );
    let out = dry
        .handle("c1", "b1", "search_notes", &json!({"query": "ねこ"}))
        .await;
    assert!(
        matches!(out, InvokeOutcome::Ok(ref v) if v == &json!({"dry_run": true, "kind": "search_notes", "query": "ねこ"}))
    );
}
