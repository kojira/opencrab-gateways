//! D-1201: 会話の発言者名。実 binary を mock core と偽 nostaro につないで、said に載る名前を確かめる。

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Value};

struct Gateway(Child);

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `following` は alice の petname を返し、`watch` は 4 人の投稿を id を変えながら流し続ける偽 nostaro。
fn write_fake_nostaro(dir: &std::path::Path, authors: &[(String, Value)], alice: &str) {
    let following = json!({"count": 1, "users": [{"hex": alice, "petname": "ありす"}]});
    std::fs::write(dir.join("following.json"), following.to_string()).unwrap();
    let events: String = authors
        .iter()
        .map(|(pubkey, name)| {
            let mut event = json!({
                "id": "EVENT_ID", "pubkey": pubkey, "created_at": 1, "kind": 1, "content": "hi", "tags": [],
            });
            if !name.is_null() {
                event["author_name"] = name.clone();
            }
            format!("{event}\n")
        })
        .collect();
    std::fs::write(dir.join("events.jsonl"), events).unwrap();
    let script = format!(
        r#"#!/bin/sh
for argument in "$@"; do
  case "$argument" in
    --out=*) out="${{argument#--out=}}" ;;
    following|watch) command="$argument" ;;
  esac
done
case "$command" in
  following) cat '{dir}/following.json' > "$out" ;;
  watch)
    n=0
    while [ $n -lt 100 ]; do
      while read -r line; do
        n=$((n + 1))
        printf '%s\n' "$line" | sed "s/EVENT_ID/$(printf '%064x' $n)/"
      done < '{dir}/events.jsonl'
      sleep 0.2
    done ;;
  *) exit 1 ;;
esac
"#,
        dir = dir.display()
    );
    let bin = dir.join("nostaro");
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn said_carries_the_petname_then_the_shown_name_and_is_never_lost_to_a_name() {
    let dir = tempfile::tempdir().unwrap();
    let hex = |digit: &str| digit.repeat(64);
    let (alice, bob, carol, dave) = (hex("b"), hex("c"), hex("d"), hex("e"));
    write_fake_nostaro(
        dir.path(),
        &[
            (alice.clone(), json!("Alice")),
            (bob.clone(), json!("b".repeat(40))),
            (carol.clone(), json!("\u{200B}\n")),
            (dave.clone(), Value::Null),
        ],
        &alice,
    );
    let config = json!({
        "relays": ["wss://relay.invalid"],
        "self_pubkey": hex("a"),
        "name": "crab",
        "access": {"owner": [alice], "trusted_users": [bob, carol, dave]},
    });
    let socket = dir.path().join("core.sock");
    let placement = dir.path().join("placement.json");
    std::fs::write(
        &placement,
        json!({
            "core_socket": socket,
            "nostaro_bin": dir.path().join("nostaro"),
            "instances": [{
                "instance_id": "00000000-0000-4000-8000-000000000001",
                "agent_id": "agent",
                "address": "nostr-agent",
                "config_b64": base64::engine::general_purpose::STANDARD.encode(config.to_string()),
            }],
        })
        .to_string(),
    )
    .unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let _gateway = Gateway(
        Command::new(env!("CARGO_BIN_EXE_nostr-gateway"))
            .arg("instance")
            .arg(&placement)
            .stdin(Stdio::null())
            .env_remove("NOSTARO_SECRET_KEY")
            .spawn()
            .unwrap(),
    );
    let (mut stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());

    // 作者ごとに、最後に届いた said の名前。petname は最初の取得が終わってから付く。
    let mut labels: BTreeMap<String, Option<String>> = BTreeMap::new();
    let start = Instant::now();
    while labels.len() < 4 || labels[&alice].as_deref() != Some("ありす") {
        assert!(start.elapsed() < Duration::from_secs(20), "{labels:?}");
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let frame: Value = serde_json::from_str(&line).unwrap();
        if let Some(id) = frame.get("id") {
            let mut ok = json!({"id": id, "m": "ok"});
            if frame["m"] == "said" {
                ok["seq"] = json!(1);
            }
            writeln!(stream, "{ok}").unwrap();
        }
        if frame["m"] == "said" {
            labels.insert(
                frame["author_id"].as_str().unwrap().to_string(),
                frame["author_label"].as_str().map(str::to_string),
            );
        }
    }
    let shown_name = format!("{}…", "b".repeat(30));
    assert_eq!(labels[&bob].as_deref(), Some(shown_name.as_str()));
    assert_eq!(labels[&carol], None, "a name with nothing visible");
    assert_eq!(labels[&dave], None, "no name at all");
}
