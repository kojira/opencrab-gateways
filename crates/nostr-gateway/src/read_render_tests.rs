//! D-1118: nostaro の JSON → 短い本文。サンプルは偽の鍵・偽の本文。

use super::*;

/// 偽の作者（hex）。npub は `crate::refs::npub` で引く。
pub(crate) const ALICE: &str = "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";
pub(crate) const BOB: &str = "4d4b6cd1361032ca9bd2aeb9d900aa4d45d9ead80ac9423374c451a7254d0766";
pub(crate) fn id(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

pub(crate) fn event(n: u8, author: &str, created_at: i64, content: &str, tags: Value) -> Value {
    json!({
        "id": id(n), "pubkey": author, "created_at": created_at, "kind": 1,
        "content": content, "tags": tags, "sig": "00".repeat(64),
    })
}

pub(crate) fn extras_doc() -> (Value, Value) {
    (
        json!({ALICE: {"name": "alice", "display_name": "Alice"}, BOB: {"name": "bob", "display_name": null}}),
        json!({id(1): {"replies": 1, "reposts": 2, "reactions": 3}}),
    )
}

/// timeline の JSON（nostaro `timeline --out-format json --with-names --with-counts`）。
pub(crate) fn timeline_doc() -> Value {
    let (profiles, counts) = extras_doc();
    let long = "あ".repeat(200);
    json!({
        "count": 2,
        "notes": [
            {"event": event(1, ALICE, 1_796_000_000, "おはよう\nhttps://img.example.com/a.png", json!([])),
             "following": true, "is_self": false, "reactions": []},
            {"event": event(2, BOB, 1_795_999_000, &long, json!([["e", id(1), "", "reply"]])),
             "following": true, "is_self": false, "reactions": []},
        ],
        "profiles": profiles,
        "counts": counts,
    })
}

#[test]
fn a_listing_is_compact_with_ids_usable_by_other_operations() {
    let doc = timeline_doc();
    let result = listing_result(&doc, "notes", 2);
    let text = result["notes"].as_str().unwrap();
    let alice = format!(
        "Alice ({}) 2026-11-30 00:53 ↩1 🔁2 ♥3 [画像1枚]\nおはよう\nhttps://img.example.com/a.png\n🖼 https://img.example.com/a.png\n{}",
        crate::refs::npub(ALICE),
        crate::refs::note_id(&id(1))
    );
    assert!(text.contains(&alice), "{text}");
    // name だけの人は name、数の無い投稿は数を出さない。本文は 150 書記素で切る。
    let bob_head = format!("bob ({}) 2026-11-30 00:36 [返信]\n", crate::refs::npub(BOB));
    assert!(text.contains(&bob_head), "{text}");
    assert!(text.contains(&format!("{}…（続きは resolve）", "あ".repeat(150))));
    assert!(!text.contains(&"あ".repeat(151)));
    assert_eq!(result["images"], json!(["https://img.example.com/a.png"]));
    // 出てくる id はそのまま reply / reaction / repost の event に渡せる。
    let note = crate::refs::note_id(&id(2));
    assert_eq!(crate::refs::event_hex(&note), Some(id(2)));
}

#[test]
fn cursor_round_trips_as_the_oldest_created_at_minus_one() {
    let doc = timeline_doc();
    // 満杯のページ: 次は最も古い投稿の 1 秒前まで。
    let cursor = listing_result(&doc, "notes", 2)["next_cursor"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(cursor, "1795998999");
    assert_eq!(parse_cursor(Some(&cursor)), Ok(Some(1_795_998_999)));
    // 満杯でなければ終わり。
    assert_eq!(listing_result(&doc, "notes", 8)["next_cursor"], "");
    assert_eq!(parse_cursor(Some("")), Ok(None));
    assert_eq!(parse_cursor(None), Ok(None));
    assert_eq!(parse_cursor(Some("page2")), Err(()));
}

#[test]
fn an_empty_listing_says_so() {
    let result = listing_result(&json!({"count": 0, "events": []}), "events", 8);
    assert_eq!(result["notes"], "（投稿はありません）");
    assert_eq!(result["next_cursor"], "");
}

#[test]
fn reply_parent_and_root_follow_nip10() {
    let t = |v: Value| serde_json::from_value::<Vec<Vec<String>>>(v).unwrap();
    let marked = t(json!([["e", id(1), "", "root"], ["e", id(2), "", "reply"]]));
    assert_eq!(reply_parent(&marked), Some(id(2)));
    assert_eq!(thread_root(&marked), Some(id(1)));
    let to_root = t(json!([["e", id(1), "", "root"]]));
    assert_eq!(reply_parent(&to_root), Some(id(1)));
    let positional = t(json!([["e", id(1)], ["e", id(2)]]));
    assert_eq!(reply_parent(&positional), Some(id(2)));
    assert_eq!(thread_root(&positional), Some(id(1)));
    let mention = t(json!([["e", id(1), "", "mention"]]));
    assert_eq!(reply_parent(&mention), None);
    assert_eq!(thread_root(&mention), None);
}

/// nostaro `get --with-refs` の JSON。返信先・スレッドの最初・引用（q タグと本文の nostr:note）。
pub(crate) fn get_doc() -> Value {
    let (profiles, counts) = extras_doc();
    let quoted_note = crate::refs::note_id(&id(4));
    let target = event(
        1,
        ALICE,
        1_796_000_000,
        &format!("{}\nこれ見て nostr:{quoted_note}", "全文".repeat(100)),
        json!([
            ["e", id(2), "", "root"],
            ["e", id(3), "", "reply"],
            ["q", id(5)]
        ]),
    );
    json!({
        "count": 1,
        "events": [target],
        "missing": [],
        "refs": [
            {"of": id(1), "role": "parent", "id": id(3), "event": event(3, BOB, 1_795_990_000, "親の投稿", json!([["e", id(2), "", "root"]]))},
            {"of": id(1), "role": "root", "id": id(2), "event": event(2, BOB, 1_795_980_000, "最初の投稿", json!([]))},
            {"of": id(1), "role": "quote", "id": id(5), "event": null},
            {"of": id(1), "role": "quote", "id": id(4), "event": event(4, ALICE, 1_795_970_000, "引用された投稿", json!([]))},
        ],
        "profiles": profiles,
        "counts": counts,
    })
}

#[test]
fn resolve_of_a_note_gives_full_text_and_its_references() {
    let result = resolve_event_result(&get_doc()).unwrap();
    let post = result["post"].as_str().unwrap();
    assert!(post.contains(&"全文".repeat(100)), "全文を切らない: {post}");
    assert!(post.contains("[返信・引用あり]"), "{post}");
    let note = crate::refs::note_id;
    assert_eq!(result["id"], note(&id(1)));
    assert_eq!(result["reply_parent"], note(&id(3)));
    assert_eq!(result["reply_root"], note(&id(2)));
    assert_eq!(result["quotes"], json!([note(&id(5)), note(&id(4))]));
    let referenced = result["referenced"].as_str().unwrap();
    for want in [
        format!("【返信先】bob ({})", crate::refs::npub(BOB)),
        "親の投稿".to_string(),
        "【スレッドの最初】".to_string(),
        "最初の投稿".to_string(),
        format!("【引用】{}（見つからない）", note(&id(5))),
        "引用された投稿".to_string(),
    ] {
        assert!(
            referenced.contains(&want),
            "missing {want:?} in\n{referenced}"
        );
    }
}

#[test]
fn resolve_of_a_missing_note_is_none() {
    assert!(resolve_event_result(&json!({"count": 0, "events": [], "missing": [id(1)]})).is_none());
}

#[test]
fn resolve_of_a_user_gives_the_kind0_fields() {
    let doc = json!({
        "hex": ALICE,
        "npub": crate::refs::npub(ALICE),
        "metadata": {"name": "alice", "display_name": "Alice", "about": "テスト用", "picture": "https://img.example.com/p.png", "nip05": null},
    });
    let result = resolve_user_result(&doc);
    assert_eq!(result["npub"], crate::refs::npub(ALICE));
    assert_eq!(result["name"], "alice");
    assert_eq!(result["about"], "テスト用");
    assert!(result.get("nip05").is_none(), "null の項目は出さない");
    let missing = resolve_user_result(&json!({"hex": ALICE, "metadata": null}));
    assert_eq!(missing["profile"], "プロフィール(kind:0)が見つからない");
}

#[test]
fn a_thread_is_parents_then_the_note_then_indented_replies() {
    let (profiles, counts) = extras_doc();
    let doc = json!({
        "events": [event(2, ALICE, 1_796_000_100, "対象の投稿", json!([["e", id(1), "", "root"]]))],
        "ancestors": [event(1, BOB, 1_796_000_000, "最初の投稿", json!([]))],
        "replies": [
            event(3, BOB, 1_796_000_200, "直接の返信", json!([["e", id(1), "", "root"], ["e", id(2), "", "reply"]])),
            event(4, ALICE, 1_796_000_300, "返信への返信", json!([["e", id(1), "", "root"], ["e", id(3), "", "reply"]])),
        ],
        "profiles": profiles, "counts": counts,
    });
    let text = thread_result(&doc).unwrap()["notes"]
        .as_str()
        .unwrap()
        .to_string();
    let first = text.find("最初の投稿").unwrap();
    let target = text.find("▶ Alice").unwrap();
    let direct = text.find("  直接の返信").unwrap();
    let nested = text.find("    返信への返信").unwrap();
    assert!(
        first < target && target < direct && direct < nested,
        "{text}"
    );
}

#[test]
fn a_petname_replaces_the_name_the_author_chose_everywhere() {
    let mut listing = timeline_doc();
    listing["profiles"][ALICE]["petname"] = json!("ありす\n\u{202E}さん");
    // kind:0 が無い人にも petname だけで名前が付く。
    listing["profiles"][BOB] = json!({"name": null, "display_name": null, "petname": "ぼぶ"});
    let alice = format!("ありすさん ({}) ", crate::refs::npub(ALICE));
    let bob = format!("ぼぶ ({}) ", crate::refs::npub(BOB));
    let text = listing_result(&listing, "notes", 2)["notes"].to_string();
    assert!(text.contains(&alice) && text.contains(&bob), "{text}");
    assert!(!text.contains("Alice"), "本人の表示名は出さない: {text}");

    let mut note = get_doc();
    note["profiles"] = listing["profiles"].clone();
    let resolved = resolve_event_result(&note).unwrap();
    assert!(resolved["post"].as_str().unwrap().starts_with(&alice));
    assert!(resolved["referenced"].as_str().unwrap().contains(&bob));

    let thread = json!({"events": note["events"], "profiles": listing["profiles"]});
    let text = thread_result(&thread).unwrap()["notes"].to_string();
    assert!(text.contains(&alice), "{text}");

    // 見える文字の無い petname は無いのと同じ。
    listing["profiles"][ALICE]["petname"] = json!("\u{200B} ");
    let text = listing_result(&listing, "notes", 2)["notes"].to_string();
    assert!(text.contains("Alice ("), "{text}");
}

#[test]
fn resolve_of_a_user_takes_the_petname_only_from_the_top_of_the_document() {
    let mut doc = json!({
        "hex": ALICE,
        "petname": " ありす\n",
        "metadata": {"name": "alice", "petname": "偽の呼び名"},
    });
    let result = resolve_user_result(&doc);
    assert_eq!(result["petname"], "ありす");
    assert_eq!(result["name"], "alice");
    doc.as_object_mut().unwrap().remove("petname");
    assert!(resolve_user_result(&doc).get("petname").is_none());
    // kind:0 が無くても petname は出る。
    let no_profile = json!({"hex": ALICE, "petname": "ありす", "metadata": null});
    assert_eq!(resolve_user_result(&no_profile)["petname"], "ありす");
}
