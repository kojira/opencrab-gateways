//! 読むだけの op（D-1118）: resolve / read_author_notes / read_timeline / read_thread /
//! search_notes。すべて inline・read_only で、結果は同じターンで返る。
//!
//! nostaro を `--out <file> --out-format json` で起こし、その JSON を [`crate::read_render`] で
//! 短い本文へ直す。参照（e番号・note1・nevent1・npub・nprofile・hex）の解釈は [`crate::refs`]。

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

use opencrab_gate_client::InvokeOutcome;

use super::{str_field, NostrInvokeHandler};
use crate::read_render as render;
use crate::refs::{self, Ref};

/// 1 ページの既定件数。1 件の本文を [`render::NOTE_TEXT_SHOWN`] 書記素で切って、1 回の結果が
/// core の tool 結果の目安（およそ 2,500 トークン）に収まる数。
pub(crate) const DEFAULT_READ_LIMIT: usize = 8;
pub(crate) const MAX_READ_LIMIT: usize = 100;
/// read_thread でたどる親の数。
pub(crate) const DEFAULT_DEPTH: usize = 6;
pub(crate) const MAX_DEPTH: usize = 10;
/// nostaro の 1 回の読みは relay ごとに最大 10 秒待つ。件数・名前・数の読みが続くので余裕を取る。
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// NIP-50 検索を受けるリレー（設定の `search_relays` が空のとき）。投稿用のリレーは検索に
/// 答えないことが多い。
pub const DEFAULT_SEARCH_RELAYS: &[&str] = &["wss://search.nos.today"];

pub(crate) const READ_OPERATIONS: &[&str] = &[
    "read_author_notes",
    "read_thread",
    "read_timeline",
    "resolve",
    "search_notes",
];

/// 読む op の説明に共通する、結果の形と大きさ。
const READ_SIZE: &str = "結果は同じターンで返る。投稿ごとに 作者（表示名と npub）・時刻(UTC)・返信/リポスト/リアクション数・本文（150字で切る）・画像の https URL・note1… の id を返し、結果の images に全画像の URL を並べる（view_image の url に渡すと画像を見られる）。id は reply / reaction / repost の event に、npub は read_author_notes の user にそのまま渡せる。1 回の結果がおよそ 2,500 トークンを超えると、本文は会話に入らずファイルに保存され、その場所だけが返る（ws_read で読める）。既定の limit は収まる目安。続きは結果の next_cursor を cursor に渡して読む。";

fn decl(name: &str, description: String, input: Value, sharing: &str) -> Value {
    json!({
        "name": name,
        "description": description,
        "input_schema": input,
        "output_schema": null,
        "callback_schema": null,
        "authorization": {"allowed_callers": ["co_agent", "guest", "owner", "trusted"]},
        "dispatch": "inline",
        "sub_engine": "not_exposed",
        "sharing": sharing,
        "effect": "read_only",
    })
}

/// 読む op の宣言（name 昇順は呼び出し側で並べ直す）。
pub(crate) fn read_declarations() -> Vec<Value> {
    let str_prop = |d: &str| json!({"type": "string", "description": d});
    let ref_prop =
        |d: &str| json!({"type": "string", "description": d, "x-opencrab-short-ref": true});
    let num = |d: String| json!({"type": "integer", "description": d});
    let limit = || {
        num(format!(
            "件数（既定 {DEFAULT_READ_LIMIT}、最大 {MAX_READ_LIMIT}）"
        ))
    };
    let cursor = || str_prop("前の結果の next_cursor（続きを読むとき）");
    vec![
        decl(
            "read_author_notes",
            format!("ある人の過去の投稿(kind:1)を新しい順に読む。user に会話の u番号、npub、nprofile か 64桁hex。{READ_SIZE}"),
            json!({"type": "object", "required": ["user"], "properties": {
                "user": ref_prop("読む相手（u番号、npub、nprofile、64桁hex）"),
                "limit": limit(), "cursor": cursor(),
            }}),
            "agent_bound",
        ),
        decl(
            "read_thread",
            format!("投稿のスレッド（返信先をさかのぼった親の投稿と、その投稿への返信）を読む。event に会話の e番号、note1…、nevent1… か 64桁hex。本文は省略せずに返す。limit は返信の件数。{READ_SIZE}"),
            json!({"type": "object", "required": ["event"], "properties": {
                "event": ref_prop("読む投稿（e番号、note1…、nevent1…、64桁hex）"),
                "depth": num(format!("さかのぼる親の数（既定 {DEFAULT_DEPTH}、最大 {MAX_DEPTH}）")),
                "limit": limit(),
            }}),
            "conversation_bound",
        ),
        decl(
            "read_timeline",
            format!("自分のホームタイムライン（フォロー中の人と自分の投稿）を新しい順に読む。{READ_SIZE}"),
            json!({"type": "object", "properties": {"limit": limit(), "cursor": cursor()}}),
            "agent_bound",
        ),
        decl(
            "resolve",
            "投稿かユーザーの詳細を取得する（会話で省略された全文や、投稿の画像・返信先・引用先、相手のプロフィールを確かめる）。ref に会話の e番号か u番号、note1… / nevent1… / npub… / nprofile…（nostr: 付きでも可）、または 64桁hex。結果は同じターンで返る。投稿なら: 作者・時刻(UTC)・返信/リポスト/リアクション数・本文（全文）・画像の https URL（images。view_image の url に渡すとその画像を見られる）・返信先(reply_parent)とスレッドの最初(reply_root)と引用先(quotes)の note1… の id、それらの投稿の中身(referenced)。ユーザーなら: npub とプロフィール(kind:0)の各項目（name、display_name、about、picture、nip05 など）。id は reply / reaction / repost の event にそのまま渡せる。".to_string(),
            json!({"type": "object", "required": ["ref"], "properties": {
                "ref": ref_prop("投稿かユーザー（e番号、u番号、note1…、nevent1…、npub…、nprofile…、64桁hex）"),
            }}),
            "conversation_bound",
        ),
        decl(
            "search_notes",
            format!("Nostr の投稿(kind:1)を全文検索する（NIP-50。検索に対応したリレーに問い合わせる）。query に検索語。{READ_SIZE}"),
            json!({"type": "object", "required": ["query"], "properties": {
                "query": str_prop("検索語"), "limit": limit(), "cursor": cursor(),
            }}),
            "agent_bound",
        ),
    ]
}

fn clamp(value: Option<&Value>, default: usize, max: usize) -> usize {
    match value.and_then(Value::as_u64) {
        Some(0) | None => default,
        Some(n) => (n as usize).min(max),
    }
}

/// 読む op の nostaro argv（`--config` と `--out` は実行時に足す）。入力が不正なら None。
pub(crate) fn read_argv(operation: &str, payload: &Value) -> Option<Vec<String>> {
    let limit = clamp(payload.get("limit"), DEFAULT_READ_LIMIT, MAX_READ_LIMIT).to_string();
    let until = render::parse_cursor(str_field(payload, "cursor")).ok()?;
    let page = |mut argv: Vec<String>| {
        argv.extend(["--limit".to_string(), limit.clone()]);
        if let Some(until) = until {
            argv.extend(["--until".to_string(), until.to_string()]);
        }
        argv.extend(["--with-names".to_string(), "--with-counts".to_string()]);
        argv
    };
    let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    Some(match operation {
        "read_author_notes" => {
            let user = refs::user_hex(str_field(payload, "user")?)?;
            page(s(&["timeline", "--author", &user]))
        }
        "read_timeline" => page(s(&["timeline", "--follows-only"])),
        "search_notes" => {
            let query = str_field(payload, "query").filter(|q| !q.trim().is_empty())?;
            // 検索語は `--` の後ろ（`-` 始まりでも positional）。`--` 以降に flag は置けない。
            let mut argv = page(s(&["search"]));
            argv.extend(["--".to_string(), query.to_string()]);
            argv
        }
        "read_thread" => {
            let id = refs::event_hex(str_field(payload, "event")?)?;
            let depth = clamp(payload.get("depth"), DEFAULT_DEPTH, MAX_DEPTH).to_string();
            s(&[
                "get",
                "--ancestors",
                &depth,
                "--replies",
                &limit,
                "--with-names",
                "--with-counts",
                "--",
                &id,
            ])
        }
        "resolve" => match refs::parse_ref(str_field(payload, "ref")?)? {
            Ref::Event(id) | Ref::Hex(id) => event_argv(&id),
            Ref::User(hex) => profile_argv(&hex),
        },
        _ => return None,
    })
}

fn event_argv(id: &str) -> Vec<String> {
    [
        "get",
        "--with-refs",
        "--with-names",
        "--with-counts",
        "--",
        id,
    ]
    .map(str::to_string)
    .to_vec()
}

fn profile_argv(hex: &str) -> Vec<String> {
    ["profile", "show", "-p", hex].map(str::to_string).to_vec()
}

/// nostaro の JSON を結果へ。resolve の投稿が無ければ None（呼び出し側が user として読み直す）。
pub(crate) fn read_result(operation: &str, argv: &[String], document: &Value) -> Option<Value> {
    let limit = argv
        .iter()
        .position(|a| a == "--limit" || a == "--replies")
        .and_then(|i| argv.get(i + 1))
        .and_then(|n| n.parse().ok())
        .unwrap_or(DEFAULT_READ_LIMIT);
    match operation {
        "read_author_notes" | "read_timeline" => {
            Some(render::listing_result(document, "notes", limit))
        }
        "search_notes" => Some(render::listing_result(document, "events", limit)),
        "read_thread" => render::thread_result(document),
        "resolve" if argv.first().map(String::as_str) == Some("profile") => {
            Some(render::resolve_user_result(document))
        }
        "resolve" => render::resolve_event_result(document),
        _ => None,
    }
}

impl NostrInvokeHandler {
    /// 読む op の実行。入力不正・nostaro の失敗・見つからないは Rejected（副作用が無いので）。
    pub(super) async fn read_operation(&self, operation: &str, payload: &Value) -> InvokeOutcome {
        let Some(mut argv) = read_argv(operation, payload) else {
            tracing::warn!(operation, "read rejected before any nostaro invocation");
            return InvokeOutcome::Rejected;
        };
        if operation == "search_notes" {
            let relays: Vec<String> = self
                .search_relays
                .iter()
                .flat_map(|r| ["--relay".to_string(), r.clone()])
                .collect();
            argv.splice(1..1, relays);
        }
        let Some(document) = self.read_json(&argv).await else {
            return InvokeOutcome::Rejected;
        };
        if let Some(result) = read_result(operation, &argv, &document) {
            return InvokeOutcome::Ok(result);
        }
        // 64桁hex の resolve で投稿が無ければ、pubkey として読み直す。
        if operation == "resolve" {
            if let Some(Ref::Hex(hex)) = str_field(payload, "ref").and_then(refs::parse_ref) {
                let argv = profile_argv(&hex);
                if let Some(document) = self.read_json(&argv).await {
                    if document["metadata"].is_object() {
                        return InvokeOutcome::Ok(render::resolve_user_result(&document));
                    }
                }
            }
        }
        InvokeOutcome::Rejected
    }

    /// nostaro を `--out <tmp> --out-format json` 付きで起こし、その JSON を返す。
    async fn read_json(&self, argv: &[String]) -> Option<Value> {
        let out = self.read_out_path();
        // `--out` は nostaro の global flag。argv の `--`（以降は positional）より前に置く。
        let mut full = vec![
            format!("--out={}", out.display()),
            "--out-format=json".to_string(),
        ];
        full.extend(argv.iter().cloned());
        let mut cmd = self.command(&full);
        let result = tokio::time::timeout(READ_TIMEOUT, cmd.output()).await;
        let raw = std::fs::read_to_string(&out);
        let _ = std::fs::remove_file(&out);
        match result {
            Ok(Ok(output)) if output.status.success() => {}
            Ok(Ok(output)) => {
                tracing::warn!(code = ?output.status.code(), stderr = %crate::post::log_text(&String::from_utf8_lossy(&output.stderr)), "nostaro read non-zero exit");
                return None;
            }
            Ok(Err(error)) => {
                tracing::warn!(%error, "nostaro read spawn failed");
                return None;
            }
            Err(_) => {
                tracing::warn!("nostaro read timeout");
                return None;
            }
        }
        serde_json::from_str(&raw.ok()?).ok()
    }

    fn read_out_path(&self) -> PathBuf {
        self.config_path
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("nostaro-read-{}.json", uuid::Uuid::new_v4()))
    }
}

#[cfg(test)]
#[path = "read_tests.rs"]
mod tests;
