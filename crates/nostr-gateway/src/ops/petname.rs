//! `petname`: フォロー中の相手に自分用の呼び名を付ける・消す（D-1201）。
//!
//! petname は自分のフォローリスト（kind:3）の中にある。全件を先に検証し、0600 の一時ファイルへ
//! 書いて `nostaro petname set --from-file <file>` を 1 回だけ呼ぶ（公開は最大 1 回）。

use serde_json::{json, Value};

use opencrab_gate_client::InvokeOutcome;

use super::{run_to_outcome, NostrInvokeHandler, Run};
use crate::author_name::one_line;
use crate::follow_targets::{TargetFile, MAX_TARGETS};
use crate::refs::{npub, user_hex};

pub(super) const DESCRIPTION: &str = "フォロー中の相手に、自分用の呼び名（petname）を付ける・変える・消す。付けた名前は、以後タイムラインと会話でその人の名前として見える（本人の表示名より優先）。1人だけなら user に会話の u番号か npub、name に呼び名を渡す。消すときは name の代わりに remove=true を渡す。複数まとめてなら users に配列で渡す。例: users=[{\"user\":\"npub1...\",\"name\":\"ありす\"}]（この中では name を空文字にすると消える）。まとめて渡せばフォローリスト(kind:3)の公開は1回だけ。呼び名はフォローリストに載って公開され、誰でも見られるので、見られて困ることは書かない。フォローしていない相手には付けられず、フォローを外すと呼び名も消える。結果は changed（付いた・変わった人。消した人は petname が空文字）、unchanged（もともと同じ）、not_following（フォローしていないので付かなかった人）。";

pub(super) fn input_schema() -> Value {
    json!({"type": "object", "properties": {
        "user": {
            "type": "string",
            "description": "1人だけ指定するときの相手（会話の u番号、または npub / nprofile / 64桁hex）。name か remove=true も渡す。",
            "x-opencrab-short-ref": true
        },
        "name": {"type": "string", "description": "user に付ける呼び名。"},
        "remove": {"type": "boolean", "description": "true で user の呼び名を消す（name とは同時に使えない）。users には効かない。"},
        "users": {
            "type": "array",
            "items": {"type": "object", "required": ["user", "name"], "properties": {
                "user": {"type": "string", "description": "相手の npub / nprofile / 64桁hex（u番号は不可）"},
                "name": {"type": "string", "description": "付ける呼び名。空文字で削除。"}
            }},
            "description": "まとめて指定する対象。会話の u番号はここでは使えないので、上の user に渡す。最大100件。"
        }
    }})
}

/// 相手（64 桁 hex）と付ける名前。空文字は削除。
type Petname = (String, String);

fn parse_entry(user: &str, name: &Value) -> Result<Petname, &'static str> {
    let hex = user_hex(user).ok_or(
        "user が hex でも npub でもありません（会話の u番号は最上位の user に渡してください）",
    )?;
    let name = name
        .as_str()
        .ok_or("name は文字列で指定してください（1人の呼び名を消すときは remove=true）")?;
    if name.is_empty() {
        return Ok((hex, String::new()));
    }
    // 見えない文字だけの名前を「削除」と読み替えない。
    let name = one_line(name).ok_or("name に見える文字がありません")?;
    Ok((hex, name))
}

/// 最上位の `name` / `remove` が表す名前。core は任意の引数の空文字を「渡していない」とみなして
/// 落とすので（D-1150）、最上位の削除は空文字では届かない。名前の渡し忘れを削除と読み替えない。
fn top_level_name(payload: &Value) -> Result<Value, &'static str> {
    let named = payload["name"].as_str().is_some_and(|n| !n.is_empty());
    match &payload["remove"] {
        Value::Bool(true) if named => Err("name と remove=true は同時に指定できません"),
        Value::Bool(true) => Ok(Value::String(String::new())),
        Value::Null | Value::Bool(false) => Ok(payload["name"].clone()),
        _ => Err("remove は true か false で指定してください"),
    }
}

/// payload を全件検証する。`user` → `users` の順。
fn parse_petnames(payload: &Value) -> Result<Vec<Petname>, &'static str> {
    let mut entries = Vec::new();
    let name = top_level_name(payload)?;
    match &payload["user"] {
        Value::String(user) if !user.trim().is_empty() => {
            entries.push(parse_entry(user, &name)?);
        }
        Value::Null | Value::String(_) => {
            if !name.is_null() && (name != "" || payload["remove"] == true) {
                return Err("name か remove の相手の user がありません");
            }
        }
        _ => return Err("user は文字列で指定してください"),
    }
    match &payload["users"] {
        Value::Null => {}
        Value::Array(users) => {
            for entry in users {
                let user = entry["user"]
                    .as_str()
                    .ok_or("users の要素は {\"user\",\"name\"} で指定してください")?;
                entries.push(parse_entry(user, &entry["name"])?);
            }
        }
        _ => return Err("users は配列で指定してください"),
    }
    if entries.is_empty() {
        return Err("user と name か、users が必要です");
    }
    if entries.len() > MAX_TARGETS {
        return Err("一度に指定できる件数の上限を超えています");
    }
    let mut petnames: Vec<Petname> = Vec::with_capacity(entries.len());
    for (hex, name) in entries {
        match petnames.iter().find(|(known, _)| *known == hex) {
            None => petnames.push((hex, name)),
            Some((_, known)) if *known == name => {}
            Some(_) => return Err("同じ相手に違う name が指定されています"),
        }
    }
    Ok(petnames)
}

/// nostaro の結果から、変わった人の (hex, petname)。形が違えば None。
fn changed_petnames(document: &Value) -> Option<Vec<Petname>> {
    document["changed"]
        .as_array()?
        .iter()
        .map(|entry| {
            Some((
                user_hex(entry["hex"].as_str()?)?,
                entry["petname"].as_str()?.to_string(),
            ))
        })
        .collect()
}

fn result(document: &Value, changed: &[Petname]) -> Value {
    let npubs = |key: &str| -> Vec<String> {
        document[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(npub)
            .collect()
    };
    json!({
        "published": document["published"],
        "changed": changed
            .iter()
            .map(|(hex, petname)| json!({"npub": npub(hex), "petname": petname}))
            .collect::<Vec<_>>(),
        "unchanged": npubs("unchanged"),
        "not_following": npubs("not_following"),
    })
}

impl NostrInvokeHandler {
    /// 1 件でも不正なら nostaro を起こさず拒否する。非 0 と時間切れは follow と同じ扱い。
    pub(super) async fn set_petnames(&self, payload: &Value) -> InvokeOutcome {
        let petnames = match parse_petnames(payload) {
            Ok(petnames) => petnames,
            Err(reason) => {
                tracing::warn!(reason, "petname rejected before any nostaro invocation");
                return InvokeOutcome::Rejected;
            }
        };
        let users: Vec<Value> = petnames
            .iter()
            .map(|(hex, petname)| json!({"hex": hex, "petname": petname}))
            .collect();
        let file = match TargetFile::write_text(&json!({ "users": users }).to_string()) {
            Ok(file) => file,
            Err(error) => {
                tracing::warn!(%error, "petname file could not be written");
                return InvokeOutcome::Rejected;
            }
        };
        let out = self.read_out_path();
        let argv = [
            format!("--out={}", out.display()),
            "--out-format=json".to_string(),
            "petname".to_string(),
            "set".to_string(),
            "--from-file".to_string(),
            file.path().display().to_string(),
        ];
        // 反映まで順番を離さない: 次の変更の結果を、この古い結果で上書きしない。
        let _turn = self.contact_list.lock().await;
        let run = self.edit_contact_list(&argv).await;
        let raw = std::fs::read_to_string(&out);
        let _ = std::fs::remove_file(&out);
        if !matches!(run.outcome, Run::Ok(_)) {
            tracing::warn!(
                count = petnames.len(),
                stderr = %crate::post::log_text(&run.stderr),
                "petname did not complete; nothing is reported as done"
            );
            return run_to_outcome(run.outcome);
        }
        let document: Value = raw
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let Some(changed) = changed_petnames(&document) else {
            // 成功したが、誰に付いたか分からない。付いたことにも付かなかったことにもしない。
            tracing::warn!("petname result could not be read");
            return InvokeOutcome::Indeterminate;
        };
        let result = result(&document, &changed);
        if let Some(follows) = &self.follows {
            follows.apply_petnames(changed);
        }
        InvokeOutcome::Ok(result)
    }
}

#[cfg(test)]
#[path = "petname_tests.rs"]
mod tests;
