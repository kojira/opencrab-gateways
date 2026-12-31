//! nostaro の `--out-format json` を、エージェントに返す短い本文へ直す（D-1118）。
//!
//! 1 件は「見出し（作者・時刻(UTC)・返信/リポスト/リアクション数・印）／本文／画像 URL／id」。
//! 一覧では本文を [`NOTE_TEXT_SHOWN`] 書記素で切り、resolve と read_thread では全文を出す。
//! id は `note1…`、作者は `npub1…` で、どちらもそのまま他の op に渡せる。

use serde_json::{json, Value};
use unicode_segmentation::UnicodeSegmentation;

use crate::author_name::one_line;
use crate::map::{image_urls, WatchEvent};
use crate::refs::{note_id, npub, quoted_event_ids};

/// 一覧で見せる本文の長さ（書記素）。全文は resolve で読む。
pub(crate) const NOTE_TEXT_SHOWN: usize = 150;

/// 一覧の印や件数を引くための、nostaro が付けた `profiles` / `counts`。
pub(crate) struct Extras<'a> {
    profiles: &'a Value,
    counts: &'a Value,
}

impl<'a> Extras<'a> {
    pub(crate) fn of(document: &'a Value) -> Self {
        Self {
            profiles: &document["profiles"],
            counts: &document["counts"],
        }
    }

    /// 作者の表示: 自分が付けた petname → display_name → name の順で最初にある名前と npub。
    fn author(&self, pubkey: &str) -> String {
        let profile = &self.profiles[pubkey];
        let name = ["petname", "display_name", "name"]
            .into_iter()
            .filter_map(|key| profile[key].as_str())
            .find_map(one_line);
        match name {
            Some(name) => format!("{name} ({})", npub(pubkey)),
            None => npub(pubkey),
        }
    }

    fn counts(&self, id: &str) -> String {
        let counts = &self.counts[id];
        if counts.is_null() {
            return String::new();
        }
        let n = |key: &str| counts[key].as_u64().unwrap_or(0);
        format!(" ↩{} 🔁{} ♥{}", n("replies"), n("reposts"), n("reactions"))
    }
}

/// JSON 配列の event を読む。`key` が `notes` のとき（timeline）は各要素の `event` を見る。
pub(crate) fn events_at(document: &Value, key: &str) -> Vec<WatchEvent> {
    document[key]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item.get("event").unwrap_or(item))
                .filter_map(|event| serde_json::from_value(event.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// NIP-10 の返信先: `reply` 印の e タグ、印付きで `reply` が無ければ `root`、印が無ければ最後の e。
/// `mention` 印は返信先にしない。
pub(crate) fn reply_parent(tags: &[Vec<String>]) -> Option<String> {
    let e_tags: Vec<&Vec<String>> = tags
        .iter()
        .filter(|t| t.len() >= 2 && t[0] == "e")
        .collect();
    let marker = |t: &&&Vec<String>, m: &str| t.get(3).map(String::as_str) == Some(m);
    let marked = e_tags
        .iter()
        .any(|t| t.get(3).is_some_and(|m| !m.is_empty()));
    let chosen = if marked {
        e_tags
            .iter()
            .find(|t| marker(t, "reply"))
            .or_else(|| e_tags.iter().find(|t| marker(t, "root")))
    } else {
        e_tags.last()
    }?;
    Some(chosen[1].to_ascii_lowercase())
}

/// スレッドの最初: `root` 印の e タグ、印が無ければ最初の e。返信でなければ None。
pub(crate) fn thread_root(tags: &[Vec<String>]) -> Option<String> {
    let e_tags: Vec<&Vec<String>> = tags
        .iter()
        .filter(|t| t.len() >= 2 && t[0] == "e")
        .collect();
    let marked = e_tags
        .iter()
        .any(|t| t.get(3).is_some_and(|m| !m.is_empty()));
    let root = if marked {
        e_tags
            .iter()
            .find(|t| t.get(3).map(String::as_str) == Some("root"))?
    } else {
        e_tags.first()?
    };
    Some(root[1].to_ascii_lowercase())
}

fn short_time(created_at: i64) -> String {
    chrono::DateTime::from_timestamp(created_at, 0)
        .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| created_at.to_string())
}

/// 1 件の本文と、その画像 URL。`full` が偽なら本文を切る。
pub(crate) fn render_note(
    note: &WatchEvent,
    extras: &Extras,
    indent: &str,
    full: bool,
) -> (String, Vec<String>) {
    let images = image_urls(note);
    let mut marks = Vec::new();
    if reply_parent(&note.tags).is_some() {
        marks.push("返信".to_string());
    }
    if !images.is_empty() {
        marks.push(format!("画像{}枚", images.len()));
    }
    if !quoted_event_ids(&note.content, &note.tags).is_empty() {
        marks.push("引用あり".to_string());
    }
    let mut head = format!(
        "{indent}{} {}{}",
        extras.author(&note.pubkey),
        short_time(note.created_at),
        extras.counts(&note.id)
    );
    if !marks.is_empty() {
        head += &format!(" [{}]", marks.join("・"));
    }
    let mut text = note.content.trim().to_string();
    if !full && text.graphemes(true).count() > NOTE_TEXT_SHOWN {
        text = text
            .graphemes(true)
            .take(NOTE_TEXT_SHOWN)
            .collect::<String>()
            + "…（続きは resolve）";
    }
    let text = text.replace('\n', &format!("\n{indent}"));
    let mut out = format!("{head}\n{indent}{text}");
    for url in &images {
        out += &format!("\n{indent}🖼 {url}");
    }
    out += &format!("\n{indent}{}", note_id(&note.id));
    (out, images)
}

/// 一覧（新しい順のまま）と全画像 URL。
pub(crate) fn render_listing(notes: &[WatchEvent], extras: &Extras) -> (String, Vec<String>) {
    let mut images = Vec::new();
    if notes.is_empty() {
        return ("（投稿はありません）".to_string(), images);
    }
    let parts: Vec<String> = notes
        .iter()
        .map(|note| {
            let (text, urls) = render_note(note, extras, "", false);
            images.extend(urls);
            text
        })
        .collect();
    (parts.join("\n\n"), images)
}

/// 次のページの cursor: 満杯のページなら最も古い `created_at - 1`（nostaro の `--until`）。
/// 満杯でなければ終わりなので空文字。
pub(crate) fn next_cursor(notes: &[WatchEvent], limit: usize) -> String {
    if notes.len() < limit {
        return String::new();
    }
    notes
        .iter()
        .map(|n| n.created_at)
        .min()
        .filter(|oldest| *oldest > 0)
        .map(|oldest| (oldest - 1).to_string())
        .unwrap_or_default()
}

/// 受け取った cursor（`next_cursor` が返した数字）。空なら None、数字でなければ Err。
pub(crate) fn parse_cursor(cursor: Option<&str>) -> Result<Option<u64>, ()> {
    match cursor.map(str::trim).filter(|c| !c.is_empty()) {
        None => Ok(None),
        Some(c) => c.parse::<u64>().map(Some).map_err(|_| ()),
    }
}

/// 一覧系 op の結果。
pub(crate) fn listing_result(document: &Value, key: &str, limit: usize) -> Value {
    let notes = events_at(document, key);
    let (text, images) = render_listing(&notes, &Extras::of(document));
    json!({"notes": text, "images": images, "next_cursor": next_cursor(&notes, limit)})
}

/// resolve（投稿）の結果。見つからなければ None。
pub(crate) fn resolve_event_result(document: &Value) -> Option<Value> {
    let note = events_at(document, "events").into_iter().next()?;
    let extras = Extras::of(document);
    let (post, images) = render_note(&note, &extras, "", true);
    let fetched: Vec<WatchEvent> = document["refs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| serde_json::from_value(r["event"].clone()).ok())
        .collect();
    let parent = reply_parent(&note.tags);
    let root = thread_root(&note.tags).filter(|root| Some(root) != parent.as_ref());
    let quotes = quoted_event_ids(&note.content, &note.tags);
    let mut referenced = Vec::new();
    let mut describe = |label: &str, id: &str| {
        let body = match fetched.iter().find(|e| e.id.eq_ignore_ascii_case(id)) {
            Some(event) => render_note(event, &extras, "", false).0,
            None => format!("{}（見つからない）", note_id(id)),
        };
        referenced.push(format!("【{label}】{body}"));
    };
    if let Some(id) = &parent {
        describe("返信先", id);
    }
    if let Some(id) = &root {
        describe("スレッドの最初", id);
    }
    for id in &quotes {
        describe("引用", id);
    }
    let mut out = json!({
        "post": post,
        "id": note_id(&note.id),
        "author": npub(&note.pubkey),
        "images": images,
    });
    if let Some(id) = &parent {
        out["reply_parent"] = json!(note_id(id));
    }
    if let Some(id) = &root {
        out["reply_root"] = json!(note_id(id));
    }
    if !quotes.is_empty() {
        out["quotes"] = json!(quotes.iter().map(|q| note_id(q)).collect::<Vec<_>>());
    }
    if !referenced.is_empty() {
        out["referenced"] = json!(referenced.join("\n\n"));
    }
    Some(out)
}

/// resolve（ユーザー）の結果: npub、自分が付けた petname、kind:0 の各項目。
///
/// petname は nostaro が文書の一番上に置いたものだけ。kind:0 は相手が書くので、その中の
/// `petname` は出さない（自分が付けた名前に見えてしまう）。
pub(crate) fn resolve_user_result(document: &Value) -> Value {
    let hex = document["hex"].as_str().unwrap_or_default();
    let mut out = json!({"npub": npub(hex), "hex": hex});
    match document["metadata"].as_object() {
        Some(fields) => {
            for (key, value) in fields {
                if !value.is_null() && key != "petname" {
                    out[key] = value.clone();
                }
            }
        }
        None => out["profile"] = json!("プロフィール(kind:0)が見つからない"),
    }
    if let Some(petname) = document["petname"].as_str().and_then(one_line) {
        out["petname"] = json!(petname);
    }
    out
}

/// read_thread の結果: 親（最初の投稿から順に）、対象（▶）、返信（字下げ）。本文は全文。
pub(crate) fn thread_result(document: &Value) -> Option<Value> {
    let target = events_at(document, "events").into_iter().next()?;
    let extras = Extras::of(document);
    let mut images = Vec::new();
    let mut parts = Vec::new();
    let mut push = |note: &WatchEvent, indent: &str, prefix: &str| {
        let (text, urls) = render_note(note, &extras, indent, true);
        images.extend(urls);
        parts.push(format!("{prefix}{text}"));
    };
    for note in events_at(document, "ancestors") {
        push(&note, "", "");
    }
    push(&target, "", "▶ ");
    for reply in events_at(document, "replies") {
        let direct = reply_parent(&reply.tags).as_deref() == Some(target.id.as_str());
        push(&reply, if direct { "  " } else { "    " }, "");
    }
    Some(json!({"notes": parts.join("\n\n"), "images": images}))
}

#[cfg(test)]
#[path = "read_render_tests.rs"]
pub(crate) mod tests;
