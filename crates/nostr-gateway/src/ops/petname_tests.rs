use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use crate::config::AccessConfig;
use crate::follows::FollowState;

/// 引数と `--from-file` の中身・モードを記録し、`reply` を `--out` へ書く偽 nostaro。
struct Fixture {
    dir: tempfile::TempDir,
    handler: NostrInvokeHandler,
    follows: Arc<FollowState>,
}

impl Fixture {
    fn new(reply: &str, exit: i32) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).display().to_string();
        let bin = PathBuf::from(path("fake-nostaro"));
        std::fs::write(path("reply.json"), reply).unwrap();
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{argv}'\ncat \"$8\" > '{file}'\n\
                 ls -l \"$8\" | cut -c1-10 > '{mode}'\ncat '{reply}' > \"${{3#--out=}}\"\nexit {exit}\n",
                argv = path("argv"),
                file = path("file"),
                mode = path("mode"),
                reply = path("reply.json"),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let follows = Arc::new(FollowState::new(AccessConfig::default(), 30));
        let handler = NostrInvokeHandler::new(bin, dir.path().join("cfg.toml"), None, false)
            .with_follows(follows.clone());
        Self {
            dir,
            handler,
            follows,
        }
    }

    async fn petname(&self, payload: Value) -> InvokeOutcome {
        use opencrab_gate_client::InvokeHandler as _;
        self.handler.handle("c1", "b1", "petname", &payload).await
    }

    fn recorded(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.path().join(name)).ok()
    }
}

fn hex(byte: &str) -> String {
    byte.repeat(32)
}

fn nothing_changed() -> String {
    json!({"published": false, "changed": [], "unchanged": [], "not_following": []}).to_string()
}

#[tokio::test]
async fn petnames_are_set_with_one_invocation_and_applied_at_once() {
    let _env = crate::ENV_LOCK.lock().await;
    let (alice, bob, carol, dave) = (hex("11"), hex("22"), hex("33"), hex("44"));
    let reply = json!({
        "published": true,
        "changed": [
            {"hex": alice, "npub": npub(&alice), "petname": "ありす"},
            {"hex": bob, "npub": npub(&bob), "petname": ""},
        ],
        "unchanged": [carol],
        "not_following": [dave],
    });
    let fixture = Fixture::new(&reply.to_string(), 0);
    fixture
        .follows
        .apply_petnames([(bob.clone(), "ぼぶ".to_string())]);
    let out = fixture
        .petname(json!({
            "user": alice, "name": " あり\n\u{202E}す ",
            "users": [
                {"user": npub(&bob), "name": ""},
                {"user": carol, "name": "carol"},
                {"user": dave, "name": "dave"},
                {"user": npub(&alice), "name": "ありす"},
            ],
        }))
        .await;
    let InvokeOutcome::Ok(value) = out else {
        panic!("petname must succeed");
    };
    assert_eq!(
        value,
        json!({
            "published": true,
            "changed": [
                {"npub": npub(&alice), "petname": "ありす"},
                {"npub": npub(&bob), "petname": ""},
            ],
            "unchanged": [npub(&carol)],
            "not_following": [npub(&dave)],
        })
    );

    let argv = fixture.recorded("argv").unwrap();
    let argv: Vec<&str> = argv.lines().collect();
    assert_eq!(argv.len(), 8, "one invocation: {argv:?}");
    assert_eq!(argv[0], "--config");
    assert!(argv[2].starts_with("--out="), "{argv:?}");
    assert_eq!(
        argv[3..7],
        ["--out-format=json", "petname", "set", "--from-file"]
    );
    let file: Value = serde_json::from_str(&fixture.recorded("file").unwrap()).unwrap();
    assert_eq!(
        file,
        json!({"users": [
            {"hex": alice, "petname": "ありす"},
            {"hex": bob, "petname": ""},
            {"hex": carol, "petname": "carol"},
            {"hex": dave, "petname": "dave"},
        ]})
    );
    assert_eq!(fixture.recorded("mode").unwrap().trim(), "-rw-------");
    for left in [argv[7], argv[2].trim_start_matches("--out=")] {
        assert!(!std::path::Path::new(left).exists(), "{left} must be gone");
    }

    // 次の取得を待たずに会話の名前へ反映される。
    assert_eq!(fixture.follows.petname(&alice).as_deref(), Some("ありす"));
    assert_eq!(fixture.follows.petname(&bob), None);
}

/// core drops an empty optional argument (D-1150), so removing one petname needs its own flag.
#[tokio::test]
async fn remove_clears_the_petname_of_user() {
    let _env = crate::ENV_LOCK.lock().await;
    let alice = hex("11");
    let reply = json!({
        "published": true,
        "changed": [{"hex": alice, "npub": npub(&alice), "petname": ""}],
        "unchanged": [], "not_following": [],
    });
    for payload in [
        json!({"user": alice, "remove": true}),
        json!({"user": alice, "remove": true, "name": "", "users": []}),
    ] {
        let fixture = Fixture::new(&reply.to_string(), 0);
        fixture
            .follows
            .apply_petnames([(alice.clone(), "ありす".to_string())]);
        assert!(matches!(
            fixture.petname(payload).await,
            InvokeOutcome::Ok(_)
        ));
        let file: Value = serde_json::from_str(&fixture.recorded("file").unwrap()).unwrap();
        assert_eq!(file, json!({"users": [{"hex": alice, "petname": ""}]}));
        assert_eq!(fixture.follows.petname(&alice), None);
    }
}

#[tokio::test]
async fn one_bad_entry_rejects_everything_before_nostaro_runs() {
    let _env = crate::ENV_LOCK.lock().await;
    let fixture = Fixture::new(&nothing_changed(), 0);
    let good = json!({"user": hex("11"), "name": "alice"});
    let too_many: Vec<Value> = (0..=MAX_TARGETS).map(|_| good.clone()).collect();
    for payload in [
        json!({}),
        json!({"users": []}),
        json!({"name": "alice"}),
        json!({"user": hex("11")}),
        json!({"user": hex("11"), "name": null}),
        json!({"user": hex("11"), "remove": false}),
        json!({"user": hex("11"), "remove": "true"}),
        json!({"user": hex("11"), "remove": true, "name": "alice"}),
        json!({"remove": true}),
        json!({"remove": true, "users": [good]}),
        json!({"user": hex("11"), "name": " \u{200B}\n"}),
        json!({"user": "u2", "name": "alice"}),
        json!({"user": 2, "name": "alice"}),
        json!({"users": good}),
        json!({"users": [good, {"user": "u2", "name": "bob"}]}),
        json!({"users": [good, {"user": hex("22")}]}),
        json!({"users": [good, hex("22")]}),
        json!({"users": [good, {"user": hex("11"), "name": "bob"}]}),
        json!({ "users": too_many }),
    ] {
        assert!(
            matches!(
                fixture.petname(payload.clone()).await,
                InvokeOutcome::Rejected
            ),
            "{payload}"
        );
    }
    assert_eq!(fixture.recorded("argv"), None);
}

#[tokio::test]
async fn a_failure_or_an_unreadable_result_is_indeterminate() {
    let _env = crate::ENV_LOCK.lock().await;
    let changed = json!({
        "published": true,
        "changed": [{"hex": hex("11"), "petname": "alice"}],
        "unchanged": [], "not_following": [],
    });
    for (reply, exit) in [
        (changed.to_string().as_str(), 1),
        ("not json", 0),
        ("{}", 0),
    ] {
        let fixture = Fixture::new(reply, exit);
        let out = fixture
            .petname(json!({"user": hex("11"), "name": "alice"}))
            .await;
        assert!(matches!(out, InvokeOutcome::Indeterminate), "{reply}");
        assert_eq!(fixture.follows.petname(&hex("11")), None, "{reply}");
    }
}

#[tokio::test]
async fn dry_run_does_not_run_nostaro() {
    use opencrab_gate_client::InvokeHandler as _;
    let fixture = Fixture::new(&nothing_changed(), 0);
    let handler = NostrInvokeHandler::new(
        fixture.dir.path().join("fake-nostaro"),
        fixture.dir.path().join("cfg.toml"),
        None,
        true,
    );
    let payload = json!({"user": hex("11"), "name": "alice"});
    let out = handler.handle("c1", "b1", "petname", &payload).await;
    assert!(matches!(out, InvokeOutcome::Ok(_)));
    assert_eq!(fixture.recorded("argv"), None);
}

#[test]
fn the_declaration_matches_follow_and_says_petnames_are_public() {
    let declarations = crate::ops::operation_declarations();
    let find = |name: &str| {
        let list = declarations.as_array().unwrap();
        list.iter().find(|d| d["name"] == name).unwrap().clone()
    };
    let (petname, follow) = (find("petname"), find("follow"));
    for key in [
        "authorization",
        "dispatch",
        "sub_engine",
        "sharing",
        "effect",
        "callback_schema",
    ] {
        assert_eq!(petname[key], follow[key], "{key}");
    }
    let properties = &petname["input_schema"]["properties"];
    assert_eq!(properties["user"]["x-opencrab-short-ref"], true);
    assert_eq!(
        properties["users"]["items"]["required"],
        json!(["user", "name"])
    );
    let description = petname["description"].as_str().unwrap();
    for fact in [
        "誰でも見られる",
        "フォローを外すと呼び名も消える",
        "タイムラインと会話",
        "公開は1回",
    ] {
        assert!(description.contains(fact), "{fact}: {description}");
    }
}
