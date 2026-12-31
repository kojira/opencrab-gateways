//! Nostr gateway の DI 能力宣言と invoke handler。
//!
//! hello に載せる能力宣言（reply/reaction/repost/say/follow/unfollow/petname/kind0/upload と、読む op
//! resolve/read_author_notes/read_timeline/read_thread/search_notes）と、core からの invoke を nostaro
//! CLI 実行へ写す handler。短縮参照(uN/eN/cN)は core が解決済みで payload に入る: `event` は発端
//! origin（`nostr:event:v1:...`）、`user`/`ref` は pubkey か origin。note1 / nevent1 / npub / nprofile /
//! hex も受ける（解釈は [`crate::refs`] の 1 か所）。秘密鍵は env(`NOSTARO_SECRET_KEY`) のみ。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

use opencrab_gate_client::{InvokeHandler, InvokeOutcome};

use crate::refs::{event_hex, user_hex};

const OP_TIMEOUT: Duration = Duration::from_secs(30);

/// hello の `operations` 配列（§9.2・確定スキーマ）。全 write は callback なし・非同期。引数は
/// セッション局所短縮参照（`event`=e番号 / `user`=u番号）。core は値の platform 意味を解釈しない。
pub fn operation_declarations() -> Value {
    operation_declarations_with_files(false)
}

pub fn operation_declarations_with_files(enabled: bool) -> Value {
    // class: 投稿・操作系は sub-engine へ出さない（not_exposed）。イベント/話者を参照する op は
    // conversation_bound、agent 全体の設定系は agent_bound（DI-02 の既存規則に対応）。
    let conv = |sub: &str, sharing: &str| json!({"sub_engine": sub, "sharing": sharing});
    let decl = |name: &str, desc: &str, input: Value, class: Value| {
        let utterance = matches!(name, "reaction" | "reply" | "repost" | "say");
        json!({
            "name": name,
            "description": desc,
            "input_schema": input,
            "output_schema": null,
            "callback_schema": null,
            "authorization": {"allowed_callers": ["co_agent", "guest", "owner", "trusted"]},
            "dispatch": if utterance { "utterance" } else { "background" },
            "sub_engine": class["sub_engine"],
            "sharing": class["sharing"],
            "effect": if utterance { "utterance" } else { "state_change" },
        })
    };
    let str_prop = |desc: &str| json!({"type": "string", "description": desc});
    // 短縮参照フィールド（uN/eN/cN）。core はこの標示 field だけを実 ID へ解決する（レビュー要望）。
    let ref_prop =
        |desc: &str| json!({"type": "string", "description": desc, "x-opencrab-short-ref": true});
    // follow/unfollow の一括指定。core が短縮参照を解決するのは top-level の文字列 field だけ
    // なので、配列側は hex か npub を渡してもらい、gateway が hex へ直す（D-1088）。
    let follow_users_prop = || {
        json!({
            "type": "array",
            "items": {"type": "string"},
            "description": "まとめて、または npub で指定する対象。各要素は 64桁hex か npub（nprofile 可）。会話の u番号は user に渡す。最大100件。"
        })
    };
    // 配列は最後に name の UTF-8 昇順へ並べ直す（読む op は ops/read.rs が宣言する）。
    let mut operations = json!([
        decl(
            "follow",
            "指定した相手をフォローする。1人だけなら user に会話の u番号を渡す。複数まとめて、または npub で指定するときは users に配列で渡す（各要素は 64桁hex か npub／nprofile）。例: users=[\"npub1...\",\"npub1...\"]。user と users は同時に渡してよく、その場合は全部フォローする。人数に関係なく follow リスト(kind:3)の公開は1回だけなので、一度にまとめて渡してよい。mode=\"replace\" にすると、今のフォローを全部その集合に置き換える（既定は追加）。",
            json!({"type": "object", "properties": {
                "user": ref_prop("1人だけ指定するときの短縮参照（例 u2）"),
                "users": follow_users_prop(),
                "mode": {
                    "type": "string",
                    "enum": ["add", "replace"],
                    "description": "add（既定）は今のフォローに追加。replace は指定した集合に置き換える。"
                },
            }}),
            conv("not_exposed", "agent_bound"),
        ),
        decl(
            "kind0",
            "自分のプロフィール(kind:0)を設定する。指定した項目だけ更新される。",
            json!({"type": "object", "properties": {
                "name": str_prop("ユーザー名"),
                "display_name": str_prop("表示名"),
                "about": str_prop("自己紹介"),
                "picture": str_prop("アイコン画像URL")
            }}),
            conv("not_exposed", "agent_bound"),
        ),
        decl(
            "petname",
            petname::DESCRIPTION,
            petname::input_schema(),
            conv("not_exposed", "agent_bound"),
        ),
        decl(
            "reaction",
            "イベントにリアクションする。event に会話の e番号か note1…（read_* や resolve の結果に出る id）、emoji に絵文字（省略可）。結果は返らない。この呼び出しだけではターンは終わらない。これで終えるなら、同じ応答の最後の行に NO_REPLY だけを書く。複数のリアクションは1回の応答でまとめて呼んでよく、分けて呼び直す必要はない。This call returns nothing. It does not end the turn by itself; to end the turn, write NO_REPLY alone on the final line of this same response. If you need N reactions, put N reaction calls in THIS response.",
            json!({"type": "object", "required": ["event"], "properties": {
                "event": ref_prop("対象イベント（e番号、または note1… / nevent1… / 64桁hex）"),
                "emoji": str_prop("リアクション絵文字（省略時は既定）")
            }}),
            conv("not_exposed", "conversation_bound"),
        ),
        decl(
            "reply",
            "reply を呼ぶ応答では、地の文に何も書かない（最後の行の NO_REPLY だけは書いてよい）。地の文は別の発言として投稿されるので、返信が二重になる。イベントに返信する。event に会話の e番号か note1…（read_* や resolve の結果に出る id）、text に返信本文。返信の本文は text にだけ書く。結果は返らない。この呼び出しだけではターンは終わらない。これで終えるなら、同じ応答の最後の行に NO_REPLY だけを書く。複数の返信は1回の応答でまとめて呼んでよく、分けて呼び直す必要はない。In a response that calls reply, write no plain text except an optional final NO_REPLY line; plain text is posted as a separate message and would duplicate the reply. Put the reply body only in text. This call returns nothing. It does not end the turn by itself; to end the turn, write NO_REPLY alone on the final line of this same response. If you need N replies, put N reply calls in THIS response.",
            json!({"type": "object", "required": ["event", "text"], "properties": {
                "event": ref_prop("返信先イベント（e番号、または note1… / nevent1… / 64桁hex）"),
                "text": str_prop("返信本文")
            }}),
            conv("not_exposed", "conversation_bound"),
        ),
        decl(
            "repost",
            "イベントをリポストする。event に会話の e番号か note1…（read_* や resolve の結果に出る id）。結果は返らない。この呼び出しだけではターンは終わらない。これで終えるなら、同じ応答の最後の行に NO_REPLY だけを書く。複数のリポストは1回の応答でまとめて呼んでよく、分けて呼び直す必要はない。This call returns nothing. It does not end the turn by itself; to end the turn, write NO_REPLY alone on the final line of this same response. If you need N reposts, put N repost calls in THIS response.",
            json!({"type": "object", "required": ["event"], "properties": {"event": ref_prop("対象イベント（e番号、または note1… / nevent1… / 64桁hex）")}}),
            conv("not_exposed", "conversation_bound"),
        ),
        decl(
            "say",
            "返信ではない新しい投稿をする。text に投稿本文。user に会話の u番号を渡すと、その人へのメンション付きで投稿する（省略可・1人）。ツールを使わずに本文を書いても同じく新規投稿として配信される。結果は返らない。この呼び出しだけではターンは終わらない。これで終えるなら、同じ応答の最後の行に NO_REPLY だけを書く。This posts a new standalone note (not a reply). Pass a u-number as user to mention that person (optional, one user). Writing plain text without any tool is also posted the same way. This call returns nothing. It does not end the turn by itself; to end the turn, write NO_REPLY alone on the final line of this same response.",
            json!({"type": "object", "required": ["text"], "properties": {
                "text": str_prop("投稿本文"),
                "user": ref_prop("メンションする相手の短縮参照（例 u2・省略可）")
            }}),
            conv("not_exposed", "conversation_bound"),
        ),
        decl(
            "unfollow",
            "指定した相手のフォローを解除する。1人だけなら user に会話の u番号を渡す。複数まとめて、または npub で指定するときは users に配列で渡す（各要素は 64桁hex か npub／nprofile）。user と users は同時に渡してよく、その場合は全部解除する。人数に関係なく follow リスト(kind:3)の公開は1回だけ。",
            json!({"type": "object", "properties": {
                "user": ref_prop("1人だけ指定するときの短縮参照（例 u2）"),
                "users": follow_users_prop(),
            }}),
            conv("not_exposed", "agent_bound"),
        ),
        decl(
            "upload",
            "workspace のファイルを Blossom へアップロードし URL を得る。path に相対パス。",
            json!({"type": "object", "required": ["path"], "properties": {"path": str_prop("アップロードするファイルの相対パス")}}),
            conv("not_exposed", "agent_bound"),
        ),
        // D-1092: watch は gateway の状態なので、保存も適用も gateway が持つ。core は宣言を
        // 汎用に投影するだけで、watch という語も保存先も知らない。
        decl(
            "watch_delete",
            "id 指定で watch を削除する。id は watch_list が返した値。削除は保存先にも反映され、実行中の取得からも外れる。",
            json!({"type": "object", "required": ["id"], "properties": {
                "id": {"type": "integer", "description": "削除する watch の id。"}
            }}),
            conv("not_exposed", "agent_bound"),
        ),

        decl(
            "watch_list",
            "この接続で設定されているタイムライン定期取得（watch）の一覧を返す。各要素: id、interval_secs、authors、keywords、kinds。",
            json!({"type": "object", "properties": {}}),
            conv("not_exposed", "agent_bound"),
        ),
        decl(
            "watch_set",
            "タイムラインを定期的に取得する設定（watch）を追加または更新する。id を省くと新規追加、id を渡すとその設定を更新する。interval_secs は取得間隔（秒・60〜86400）。authors は対象の公開鍵（hex か npub・最大2000件・空ならフォロー全体）、keywords は語の一致（最大32件）、kinds は 1/6/7 のいずれか（省略時 1）。設定はこの接続の保存先に残り、ゲートウェイを再起動しても維持される。変更は実行中の取得にすぐ反映される。範囲外の値は拒否され、設定は変わらない。",
            json!({"type": "object", "required": ["interval_secs"], "properties": {
                "id": {"type": "integer", "description": "更新する watch の id（watch_list が返した値）。省略時は新規追加。"},
                "interval_secs": {"type": "integer", "description": "取得間隔（秒）。60〜86400。"},
                "authors": {"type": "array", "items": {"type": "string"}, "description": "対象の公開鍵（hex か npub）。最大2000件。"},
                "keywords": {"type": "array", "items": {"type": "string"}, "description": "本文に含まれる語。最大32件。"},
                "kinds": {"type": "array", "items": {"type": "integer"}, "description": "対象イベント種別。1/6/7 のみ。省略時 [1]。"}
            }}),
            conv("not_exposed", "agent_bound"),
        ),
    ]);
    let list = operations.as_array_mut().unwrap();
    list.extend(read::read_declarations());
    list.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    // D-1092: watch の設定はオーナーだけに限る（他の op は co_agent / guest / trusted も可）。
    // watch_list は読むだけなので effect を read_only にする。
    for op in operations.as_array_mut().unwrap() {
        if !matches!(
            op["name"].as_str(),
            Some("watch_list" | "watch_set" | "watch_delete")
        ) {
            continue;
        }
        op["authorization"]["allowed_callers"] = json!(["owner"]);
        if op["name"] == "watch_list" {
            op["effect"] = json!("read_only");
        }
    }
    if enabled {
        for op in operations.as_array_mut().unwrap() {
            if matches!(op["name"].as_str(), Some("reply" | "say")) {
                op["input_schema"]["properties"]["files"] = json!({
                    "type":"array",
                    "items":{"type":"string", "x-opencrab-workspace-file":true},
                    "description":"Workspace files, up to 10 and 100 MiB total. Supported images, videos, MP3, PDF, text/code and fonts only; ZIP/CSV/WAV and unknown types are not supported."
                });
                let description = op["description"].as_str().unwrap().to_owned();
                op["description"] = Value::String(format!("{description} Files are uploaded publicly to share.yabu.me and their URLs appended to this note. No automatic removal or guaranteed permanence; partial uploads may remain on failure. No upload receipt or visible failure reply is guaranteed."));
            }
        }
    }
    operations
}

mod follow_run;
mod petname;
mod read;
mod watch_ops;

/// nostaro 実行結果（三結果へ写す前段）。
enum Run {
    Ok(String),
    Rejected,
    Indeterminate,
}

/// Nostr の invoke handler。nostaro CLI を実行し三結果を返す。
pub struct NostrInvokeHandler {
    nostaro_bin: PathBuf,
    config_path: PathBuf,
    secret: Option<String>,
    /// QC ハーネス（dry-run）: publish 系 invoke（reply/reaction/repost/...）を nostaro を
    /// spawn せず本文・種別を `DRY_RUN_LOG_TARGET` へ残して成功 ack する。read（resolve）は
    /// 副作用が無いので dry-run でも通常経路（外部依存が無ければ Rejected）。
    dry_run: bool,
    attachment_outbox_root: Option<PathBuf>,
    self_pubkey: String,
    upload_policy: crate::share_yabu::UploadPolicy,
    /// D-1092: この instance の watch 集合（未接続なら None＝watch 系 op は拒否）。
    watches: Option<Arc<crate::watch_store::WatchRegistry>>,
    /// D-1118: search_notes が問い合わせる NIP-50 リレー（instance config の `search_relays`）。
    /// 空なら投稿用と同じ config のリレー。投稿用のリレーは NIP-50 に答えないことが多い。
    search_relays: Vec<String>,
    /// D-1201: kind:3 を書き換えたら知らせる先（未接続なら None）。
    follows: Option<Arc<crate::follows::FollowState>>,
    /// D-1201: follow / unfollow / petname は kind:3 を読んで書き直す。同時に走ると片方の変更が
    /// 消えるので、instance ごとに 1 つずつ実行する。
    contact_list: tokio::sync::Mutex<()>,
}

impl NostrInvokeHandler {
    pub fn new(
        nostaro_bin: PathBuf,
        config_path: PathBuf,
        secret: Option<String>,
        dry_run: bool,
    ) -> Self {
        Self {
            nostaro_bin,
            config_path,
            secret,
            dry_run,
            attachment_outbox_root: None,
            self_pubkey: String::new(),
            upload_policy: crate::share_yabu::UploadPolicy::default(),
            watches: None,
            search_relays: Vec::new(),
            follows: None,
            contact_list: tokio::sync::Mutex::new(()),
        }
    }

    /// D-1201: kind:3 の書き換えを待たずに反映する先を渡す。
    pub fn with_follows(mut self, follows: Arc<crate::follows::FollowState>) -> Self {
        self.follows = Some(follows);
        self
    }

    /// D-1118: search_notes のリレー（空なら config のリレー）。
    pub fn with_search_relays(mut self, relays: &[String]) -> Self {
        self.search_relays = relays.to_vec();
        self
    }

    /// D-1092: watch の読み書き先を渡す。渡さない構成では watch 系 op を拒否する。
    pub fn with_watches(mut self, watches: Arc<crate::watch_store::WatchRegistry>) -> Self {
        self.watches = Some(watches);
        self
    }

    pub fn with_attachments(mut self, root: Option<PathBuf>, self_pubkey: String) -> Self {
        self.attachment_outbox_root = root;
        self.self_pubkey = self_pubkey;
        self
    }

    async fn attachment_urls(
        &self,
        call_id: &str,
        payload: &Value,
    ) -> Result<Vec<String>, InvokeOutcome> {
        use crate::{attachments, share_yabu};
        let mut transmission_possible = false;
        let deadline = tokio::time::Instant::now() + self.upload_policy.phase_timeout;
        let phase = async {
            let files = attachments::descriptors(payload).map_err(|_| InvokeOutcome::Rejected)?;
            if files.is_empty() {
                return Ok(Vec::new());
            }
            let keys = attachments::signer(self.secret.as_deref(), &self.self_pubkey)
                .map_err(|_| InvokeOutcome::Rejected)?;
            let verified = attachments::verify_all(self.attachment_outbox_root.as_deref(), files)
                .await
                .map_err(|_| InvokeOutcome::Rejected)?;
            let client = self.upload_policy.client().map_err(|error| {
                tracing::warn!(call_id, error = %crate::post::log_text(&error.to_string()), post_attempted = false, outcome = "rejected", "attachment http client");
                InvokeOutcome::Rejected
            })?;
            let mut urls = Vec::new();
            for (index, file) in verified.into_iter().enumerate() {
                let hash = file.sha256.clone();
                let prepared =
                    share_yabu::prepare(&self.upload_policy, &keys, file).map_err(|error| {
                        let outcome = if urls.is_empty() {
                            InvokeOutcome::Rejected
                        } else {
                            InvokeOutcome::Indeterminate
                        };
                        tracing::warn!(
                            call_id,
                            index,
                            hash,
                            error,
                            post_attempted = false,
                            outcome = outcome_name(&outcome),
                            "attachment prepare"
                        );
                        outcome
                    })?;
                // The outer timeout interrupts active I/O; this check also fences
                // a ready next stage when the deadline elapsed between polls.
                if tokio::time::Instant::now() >= deadline {
                    return Err(if urls.is_empty() {
                        InvokeOutcome::Rejected
                    } else {
                        InvokeOutcome::Indeterminate
                    });
                }
                tracing::info!(
                    call_id,
                    index,
                    hash,
                    post_attempted = false,
                    outcome = "upload_started",
                    "attachment stage"
                );
                transmission_possible = true;
                let result = share_yabu::upload(&self.upload_policy, &client, prepared).await;
                match result {
                    Ok(url) => {
                        tracing::info!(call_id, index, hash, url = %url.chars().take(2048).collect::<String>(), post_attempted = false, outcome = "uploaded", "attachment stage");
                        urls.push(url);
                    }
                    Err(error) => {
                        let rejected =
                            urls.is_empty() && matches!(error, share_yabu::UploadError::Refused(_));
                        tracing::warn!(
                            call_id,
                            index,
                            hash,
                            error = %error,
                            post_attempted = false,
                            outcome = if rejected {
                                "rejected"
                            } else {
                                "indeterminate"
                            },
                            "attachment stage"
                        );
                        return Err(if rejected {
                            InvokeOutcome::Rejected
                        } else {
                            InvokeOutcome::Indeterminate
                        });
                    }
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(InvokeOutcome::Indeterminate);
            }
            Ok(urls)
        };
        match tokio::time::timeout_at(deadline, phase).await {
            Ok(result) => result,
            Err(_) => {
                tracing::warn!(
                    call_id,
                    post_attempted = false,
                    outcome = if transmission_possible {
                        "indeterminate"
                    } else {
                        "rejected"
                    },
                    "attachment phase deadline"
                );
                Err(if transmission_possible {
                    InvokeOutcome::Indeterminate
                } else {
                    InvokeOutcome::Rejected
                })
            }
        }
    }
}

fn str_field<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload.get(key).and_then(Value::as_str)
}

fn outcome_name(outcome: &InvokeOutcome) -> &'static str {
    if matches!(outcome, InvokeOutcome::Rejected) {
        "rejected"
    } else {
        "indeterminate"
    }
}

fn run_to_outcome(run: Run) -> InvokeOutcome {
    match run {
        Run::Ok(stdout) => {
            // JSON があればそのまま、無ければ文字列として返す（write の要約）。
            let value = serde_json::from_str::<Value>(&stdout).unwrap_or(Value::String(stdout));
            InvokeOutcome::Ok(value)
        }
        Run::Rejected => InvokeOutcome::Rejected,
        Run::Indeterminate => InvokeOutcome::Indeterminate,
    }
}

#[async_trait]
impl InvokeHandler for NostrInvokeHandler {
    async fn handle(
        &self,
        call_id: &str,
        _binding_id: &str,
        operation: &str,
        payload: &Value,
    ) -> InvokeOutcome {
        // D-1092: watch はゲートウェイ自身の状態なので、nostaro もリレーも使わない。
        // dry-run でも実際に保存・適用する（外部 I/O が無いので QC でも同じ挙動になる）。
        if matches!(operation, "watch_list" | "watch_set" | "watch_delete") {
            return self.watch_operation(operation, payload);
        }
        // QC ハーネス（dry-run）: invoke を nostaro を spawn せず処理する。publish 系（発話
        // reply/reaction/repost や書き込み）は本文・種別を残して成功 ack し、実配線 E2E で
        // 配送を観測できる。read（resolve・照会クラス）は生 JSON 取得の代わりに短縮参照を
        // 返し、settle→resume が結果を読む経路（DI-08 非回帰）を観測できる。
        if self.dry_run {
            if read::READ_OPERATIONS.contains(&operation) {
                let mut echo = json!({"dry_run": true, "kind": operation});
                if let Some(fields) = payload.as_object() {
                    for (key, value) in fields {
                        echo[key] = value.clone();
                    }
                }
                return InvokeOutcome::Ok(echo);
            }
            let body = match operation {
                "reply" | "say" => str_field(payload, "text").unwrap_or_default(),
                "reaction" => str_field(payload, "emoji").unwrap_or("+"),
                _ => "",
            };
            tracing::info!(
                target: crate::post::DRY_RUN_LOG_TARGET,
                kind = operation,
                body = %body,
                "DRY_RUN invoke (not published)"
            );
            return InvokeOutcome::Ok(Value::Null);
        }
        // follow/unfollow は `users` の一括指定を受けるので、単一 argv の組み立てに入る前に分岐する
        // （D-1088）。1 件だけなら従来どおり単発の結果形を返す。
        if matches!(operation, "follow" | "unfollow") {
            return self.follow_or_unfollow(operation, payload).await;
        }
        if operation == "petname" {
            return self.set_petnames(payload).await;
        }
        // D-1118: 読む op（副作用なし・結果は同じターンで返る）。
        if read::READ_OPERATIONS.contains(&operation) {
            return self.read_operation(operation, payload).await;
        }
        // 入力欠落・不正は確定拒否（外部 I/O 0）。argv は "--" でオプション終端して positional を渡す。
        let dash = || "--".to_string();
        let mut argv: Vec<String> = match operation {
            "reply" => {
                let (Some(id), Some(text)) = (
                    str_field(payload, "event").and_then(event_hex),
                    str_field(payload, "text"),
                ) else {
                    return InvokeOutcome::Rejected;
                };
                vec!["reply".into(), dash(), id, text.to_string()]
            }
            "reaction" => {
                let Some(id) = str_field(payload, "event").and_then(event_hex) else {
                    return InvokeOutcome::Rejected;
                };
                let mut a = vec!["react".into(), dash(), id];
                if let Some(emoji) = str_field(payload, "emoji") {
                    a.push(emoji.to_string());
                }
                a
            }
            "repost" => {
                let Some(id) = str_field(payload, "event").and_then(event_hex) else {
                    return InvokeOutcome::Rejected;
                };
                vec!["repost".into(), dash(), id]
            }
            "say" => {
                let Some(text) = str_field(payload, "text").filter(|t| !t.trim().is_empty()) else {
                    return InvokeOutcome::Rejected;
                };
                let mut a = vec!["post".to_string()];
                if let Some(value) = payload.get("user") {
                    let Some(user) = value.as_str() else {
                        return InvokeOutcome::Rejected;
                    };
                    // core が u番号を pubkey へ解決済み（npub / nprofile も可）。未解決（u番号の
                    // まま等）は投稿しない。
                    let Some(user) = user_hex(user) else {
                        return InvokeOutcome::Rejected;
                    };
                    a.push("--mention".into());
                    a.push(user);
                }
                a.push(dash());
                a.push(text.to_string());
                a
            }
            "kind0" => {
                let mut a = vec!["profile".to_string(), "set".to_string()];
                let mut any = false;
                for (field, flag) in [
                    ("name", "--name"),
                    ("display_name", "--display-name"),
                    ("about", "--about"),
                    ("picture", "--picture"),
                ] {
                    if let Some(v) = str_field(payload, field) {
                        a.push(flag.to_string());
                        a.push(v.to_string());
                        any = true;
                    }
                }
                if !any {
                    return InvokeOutcome::Rejected;
                }
                a
            }
            "upload" => {
                let Some(path) = str_field(payload, "path") else {
                    return InvokeOutcome::Rejected;
                };
                vec!["upload".into(), dash(), path.to_string()]
            }
            // 宣言外は正常な core からは来ない。fail-closed。
            _ => return InvokeOutcome::Rejected,
        };
        let mut uploaded = false;
        if matches!(operation, "reply" | "say") {
            let correlation: String = call_id.chars().take(128).collect();
            let urls = match self.attachment_urls(&correlation, payload).await {
                Ok(urls) => urls,
                Err(outcome) => {
                    tracing::warn!(
                        call_id = correlation,
                        post_attempted = false,
                        outcome = outcome_name(&outcome),
                        "attachment operation stopped"
                    );
                    return outcome;
                }
            };
            if !urls.is_empty() {
                uploaded = true;
                let text = argv.last_mut().expect("reply/say text argv");
                text.push_str("\n\n");
                text.push_str(&urls.join("\n"));
            }
        }
        // ここに来るのは relay/外部へ書く op（二重投稿防止のため非ゼロ=Indeterminate）。
        let publishes = true;
        if uploaded {
            let run = self.run_capturing(&argv, publishes).await;
            let ok = matches!(run.outcome, Run::Ok(_));
            tracing::info!(call_id = %call_id.chars().take(128).collect::<String>(), post_attempted = true,
                error = %if ok { String::new() } else { crate::post::log_text(&run.stderr) },
                outcome = if ok { "ok" } else { "indeterminate" }, "attachment publication");
            if !ok {
                return InvokeOutcome::Indeterminate;
            }
            return run_to_outcome(run.outcome);
        }
        run_to_outcome(self.run(&argv, publishes).await)
    }
}

/// config path（post 用 config を共用: relays のみ・鍵は env）。
pub fn ops_config_path(socket: &Path, instance_id: &str) -> PathBuf {
    crate::post::post_config_path(socket, instance_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarations_are_sorted_and_complete() {
        let decls = operation_declarations();
        let arr = decls.as_array().unwrap();
        assert_eq!(arr.len(), 17);
        let names: Vec<&str> = arr.iter().map(|d| d["name"].as_str().unwrap()).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted, "name UTF-8 昇順（§3.1）");
        assert_eq!(
            names,
            vec![
                "follow",
                "kind0",
                "petname",
                "reaction",
                "read_author_notes",
                "read_thread",
                "read_timeline",
                "reply",
                "repost",
                "resolve",
                "say",
                "search_notes",
                "unfollow",
                "upload",
                "watch_delete",
                "watch_list",
                "watch_set"
            ]
        );
        // 全 callback なし。
        for d in arr {
            assert!(d["callback_schema"].is_null(), "第一段は callback なし");
        }
        for name in ["reaction", "reply", "repost", "say"] {
            let description = arr
                .iter()
                .find(|d| d["name"] == name)
                .and_then(|d| d["description"].as_str())
                .unwrap();
            // #923: #914（9a6af850）の英文併記形へ戻す（#922 過少化の取り消し）。
            assert!(
                description.contains("結果は返らない。この呼び出しだけではターンは終わらない。これで終えるなら、同じ応答の最後の行に NO_REPLY だけを書く。"),
                "{name} 説明文に「ターンは終わらない・NO_REPLYで終える」事実文が無い: {description}"
            );
        }
        // #923: reply は #914 英文「put N reply calls in THIS response」を含む。
        let reply_desc = arr
            .iter()
            .find(|d| d["name"] == "reply")
            .and_then(|d| d["description"].as_str())
            .unwrap();
        assert!(
            reply_desc.contains("put N reply calls in THIS response"),
            "#923: reply 説明文に #914 の N 件並置英文が無い: {reply_desc}"
        );
    }

    /// say は返信先を持たない新規投稿として `nostaro post -- <text>` を実行する。
    #[cfg(unix)]
    #[tokio::test]
    async fn say_invokes_nostaro_post_without_reply_target() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let args_path = dir.path().join("args");
        let bin = dir.path().join("fake-nostaro");
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho ok\n",
                args_path.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let handler = NostrInvokeHandler::new(bin, dir.path().join("cfg.toml"), None, false);

        let out = handler
            .handle("c1", "b1", "say", &json!({"text": "-新しいニュース"}))
            .await;
        assert!(matches!(out, InvokeOutcome::Ok(_)));
        let args = std::fs::read_to_string(&args_path).unwrap();
        let args: Vec<&str> = args.lines().collect();
        assert_eq!(
            args,
            vec![
                "--config",
                dir.path().join("cfg.toml").to_str().unwrap(),
                "post",
                "--",
                "-新しいニュース"
            ]
        );

        let pk = "ab".repeat(32);
        let out = handler
            .handle("c3", "b1", "say", &json!({"text": "やあ", "user": pk}))
            .await;
        assert!(matches!(out, InvokeOutcome::Ok(_)));
        let args = std::fs::read_to_string(&args_path).unwrap();
        let args: Vec<&str> = args.lines().skip(2).collect();
        assert_eq!(args, vec!["post", "--mention", pk.as_str(), "--", "やあ"]);

        let unresolved = handler
            .handle("c4", "b1", "say", &json!({"text": "やあ", "user": "u2"}))
            .await;
        assert!(matches!(unresolved, InvokeOutcome::Rejected));

        let empty = handler
            .handle("c2", "b1", "say", &json!({"text": "  "}))
            .await;
        assert!(matches!(empty, InvokeOutcome::Rejected));
    }

    /// #923: 発話 op（reaction / reply / repost）の description を #914（9a6af850）の英文併記形へ
    /// 戻す（#922 の過少化＝#923 の引数破損の過少因子を取り消す・DIRECTION-LOG 509）。
    /// 観測境界は `operation_declarations()` の各 description（ops_projection.rs:158 が verbatim
    /// 投影する実体）。#914 英文断片の存在（#913 断片 assert の復活）＋全文一致で pin する。
    /// 現 tip では #922 の JP-only 文が入っているため **赤**。
    #[test]
    fn utterance_descriptions_match_914_english() {
        let decls = operation_declarations();
        let arr = decls.as_array().unwrap();
        let desc = |name: &str| -> String {
            arr.iter()
                .find(|d| d["name"] == name)
                .and_then(|d| d["description"].as_str())
                .unwrap_or_else(|| panic!("op が無い: {name}"))
                .to_string()
        };

        // #914 英文併記が復活している（#913 断片 assert を戻す・#922 の否定 assert を反転）。
        for name in ["reaction", "reply", "repost"] {
            let d = desc(name);
            assert!(
                d.contains("It does not end the turn by itself"),
                "{name}: 英文のターン終了事実文が無い:\n{d}"
            );
            assert!(
                d.contains("この呼び出しだけではターンは終わらない"),
                "{name}: JP のターン終了事実文が無い:\n{d}"
            );
        }

        // 全文一致（engine の実挙動: 発話ツールだけではターンは終わらず、NO_REPLY で終える）。
        assert_eq!(
            desc("reaction"),
            "イベントにリアクションする。event に会話の e番号か note1…（read_* や resolve の結果に出る id）、emoji に絵文字（省略可）。結果は返らない。この呼び出しだけではターンは終わらない。これで終えるなら、同じ応答の最後の行に NO_REPLY だけを書く。複数のリアクションは1回の応答でまとめて呼んでよく、分けて呼び直す必要はない。This call returns nothing. It does not end the turn by itself; to end the turn, write NO_REPLY alone on the final line of this same response. If you need N reactions, put N reaction calls in THIS response.",
            "reaction 説明文が全文と一致しない"
        );
        assert_eq!(
            desc("reply"),
            "reply を呼ぶ応答では、地の文に何も書かない（最後の行の NO_REPLY だけは書いてよい）。地の文は別の発言として投稿されるので、返信が二重になる。イベントに返信する。event に会話の e番号か note1…（read_* や resolve の結果に出る id）、text に返信本文。返信の本文は text にだけ書く。結果は返らない。この呼び出しだけではターンは終わらない。これで終えるなら、同じ応答の最後の行に NO_REPLY だけを書く。複数の返信は1回の応答でまとめて呼んでよく、分けて呼び直す必要はない。In a response that calls reply, write no plain text except an optional final NO_REPLY line; plain text is posted as a separate message and would duplicate the reply. Put the reply body only in text. This call returns nothing. It does not end the turn by itself; to end the turn, write NO_REPLY alone on the final line of this same response. If you need N replies, put N reply calls in THIS response.",
            "reply 説明文が全文と一致しない"
        );
        assert_eq!(
            desc("repost"),
            "イベントをリポストする。event に会話の e番号か note1…（read_* や resolve の結果に出る id）。結果は返らない。この呼び出しだけではターンは終わらない。これで終えるなら、同じ応答の最後の行に NO_REPLY だけを書く。複数のリポストは1回の応答でまとめて呼んでよく、分けて呼び直す必要はない。This call returns nothing. It does not end the turn by itself; to end the turn, write NO_REPLY alone on the final line of this same response. If you need N reposts, put N repost calls in THIS response.",
            "repost 説明文が全文と一致しない"
        );
    }
}

#[cfg(test)]
#[path = "attachment_tests.rs"]
mod attachment_tests;

#[cfg(test)]
#[path = "follow_tests.rs"]
mod follow_tests;

#[cfg(test)]
#[path = "reply_target_tests.rs"]
mod reply_target_tests;
