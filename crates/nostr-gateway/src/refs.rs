//! 参照文字列の解釈（D-1118）。event / user / ref を受ける op はすべてここで読む。
//!
//! 受け付ける形:
//! - core が会話の短縮参照を解決した値: e番号 → origin（`nostr:event:v1:...`）、u番号 → pubkey hex。
//! - read_* の結果やエージェントが渡す Nostr の識別子: `note1…` / `nevent1…` / `npub1…` /
//!   `nprofile1…`、それらの `nostr:` URI（NIP-21）、64 桁 hex。
//!
//! 64 桁 hex だけは event id と pubkey の区別がつかない。event を取る op は event id、user を
//! 取る op は pubkey として読み、どちらも取る `resolve` は event を先に探す。

use nostr::nips::nip19::{Nip19Event, ToBech32};
use nostr::{EventId, FromBech32, PublicKey};

use crate::follow_targets::canonical_hex;
use crate::post::event_id_from_origin;

/// 解釈した参照。値はすべて小文字 64 桁 hex。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ref {
    /// event と分かるもの（origin / note1 / nevent1）。
    Event(String),
    /// user と分かるもの（npub / nprofile）。
    User(String),
    /// 64 桁 hex（event id か pubkey か、受ける側が決める）。
    Hex(String),
}

pub(crate) fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn parse_ref(input: &str) -> Option<Ref> {
    let value = input.trim();
    if let Some(id) = event_id_from_origin(value) {
        return Some(Ref::Event(id));
    }
    if is_hex64(value) {
        return Some(Ref::Hex(value.to_ascii_lowercase()));
    }
    let bare = value.strip_prefix("nostr:").unwrap_or(value);
    if bare.starts_with("note1") {
        return EventId::from_bech32(bare)
            .ok()
            .map(|id| Ref::Event(id.to_hex()));
    }
    if bare.starts_with("nevent1") {
        return Nip19Event::from_bech32(bare)
            .ok()
            .map(|event| Ref::Event(event.event_id.to_hex()));
    }
    canonical_hex(bare).map(Ref::User)
}

/// event を取る op（reply / reaction / repost / read_thread）の対象 event id。
pub(crate) fn event_hex(input: &str) -> Option<String> {
    match parse_ref(input)? {
        Ref::Event(id) | Ref::Hex(id) => Some(id),
        Ref::User(_) => None,
    }
}

/// user を取る op（say の user / read_author_notes）の pubkey。
pub(crate) fn user_hex(input: &str) -> Option<String> {
    match parse_ref(input)? {
        Ref::User(hex) | Ref::Hex(hex) => Some(hex),
        Ref::Event(_) => None,
    }
}

/// 結果に載せる event id（`note1…`）。hex でないものはそのまま返す。
pub(crate) fn note_id(hex: &str) -> String {
    EventId::from_hex(hex)
        .ok()
        .and_then(|id| id.to_bech32().ok())
        .unwrap_or_else(|| hex.to_string())
}

/// 結果に載せる user（`npub1…`）。hex でないものはそのまま返す。
pub(crate) fn npub(hex: &str) -> String {
    PublicKey::from_hex(hex)
        .ok()
        .and_then(|key| key.to_bech32().ok())
        .unwrap_or_else(|| hex.to_string())
}

/// 引用している event id（NIP-18 の `q` タグ、本文の `nostr:note1…` / `nostr:nevent1…`）。
/// 出てきた順・重複なし。
pub(crate) fn quoted_event_ids(content: &str, tags: &[Vec<String>]) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let mut push = |id: String| {
        if !ids.contains(&id) {
            ids.push(id);
        }
    };
    for tag in tags {
        if tag.first().is_some_and(|name| name == "q") {
            if let Some(id) = tag.get(1).filter(|id| is_hex64(id)) {
                push(id.to_ascii_lowercase());
            }
        }
    }
    let mut rest = content;
    while let Some(start) = rest.find("nostr:") {
        let after = &rest[start + "nostr:".len()..];
        let end = after
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(after.len());
        let token = &after[..end];
        if token.starts_with("note1") || token.starts_with("nevent1") {
            if let Some(Ref::Event(id)) = parse_ref(token) {
                push(id);
            }
        }
        rest = &after[end..];
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::nips::nip19::Nip19Profile;
    use nostr::{Keys, RelayUrl};

    fn sample_event() -> (String, String, String) {
        let hex = "ab".repeat(32);
        let id = EventId::from_hex(&hex).unwrap();
        let nevent = Nip19Event::new(id)
            .relays([RelayUrl::parse("wss://relay.example.com").unwrap()])
            .to_bech32()
            .unwrap();
        (hex, id.to_bech32().unwrap(), nevent)
    }

    #[test]
    fn event_refs_parse_from_every_form() {
        let (hex, note, nevent) = sample_event();
        for input in [
            format!("nostr:event:v1:default:{hex}"),
            format!("nostr:event:v1:watch:3:{hex}"),
            note.clone(),
            nevent.clone(),
            format!("nostr:{note}"),
            format!("nostr:{nevent}"),
            format!("  {note} "),
        ] {
            assert_eq!(parse_ref(&input), Some(Ref::Event(hex.clone())), "{input}");
            assert_eq!(event_hex(&input).as_deref(), Some(hex.as_str()), "{input}");
            assert_eq!(user_hex(&input), None, "{input}");
        }
    }

    #[test]
    fn user_refs_parse_from_every_form() {
        let keys = Keys::parse(&"01".repeat(32)).unwrap();
        let hex = keys.public_key().to_hex();
        let npub = keys.public_key().to_bech32().unwrap();
        let nprofile = Nip19Profile::new(
            keys.public_key(),
            [RelayUrl::parse("wss://relay.example.com").unwrap()],
        )
        .unwrap()
        .to_bech32()
        .unwrap();
        for input in [
            npub.clone(),
            nprofile.clone(),
            format!("nostr:{npub}"),
            format!("nostr:{nprofile}"),
        ] {
            assert_eq!(parse_ref(&input), Some(Ref::User(hex.clone())), "{input}");
            assert_eq!(user_hex(&input).as_deref(), Some(hex.as_str()), "{input}");
            assert_eq!(event_hex(&input), None, "{input}");
        }
    }

    #[test]
    fn bare_hex_is_left_to_the_operation() {
        let upper = "AB".repeat(32);
        assert_eq!(parse_ref(&upper), Some(Ref::Hex("ab".repeat(32))));
        assert_eq!(event_hex(&upper), Some("ab".repeat(32)));
        assert_eq!(user_hex(&upper), Some("ab".repeat(32)));
    }

    #[test]
    fn unresolved_short_refs_and_junk_are_refused() {
        for input in [
            "e7",
            "u2",
            "",
            "note1xyz",
            "nevent1",
            "npub1nope",
            "hello",
            &"ab".repeat(31),
        ] {
            assert_eq!(parse_ref(input), None, "{input:?}");
        }
    }

    #[test]
    fn ids_render_as_note1_and_npub_and_round_trip() {
        let (hex, note, _) = sample_event();
        assert_eq!(note_id(&hex), note);
        assert_eq!(event_hex(&note_id(&hex)), Some(hex));
        let keys = Keys::parse(&"02".repeat(32)).unwrap();
        let pk = keys.public_key().to_hex();
        assert!(npub(&pk).starts_with("npub1"));
        assert_eq!(user_hex(&npub(&pk)), Some(pk));
    }

    #[test]
    fn quotes_come_from_q_tags_and_nostr_uris_in_content() {
        let (hex, note, nevent) = sample_event();
        let other = "cd".repeat(32);
        let tags = vec![
            vec!["e".into(), "ef".repeat(32), String::new(), "reply".into()],
            vec!["q".into(), other.clone()],
            vec!["q".into(), "not-hex".into()],
        ];
        let content = format!("見て nostr:{note}、同じのを nostr:{nevent}。 nostr:npub1abc は人");
        assert_eq!(quoted_event_ids(&content, &tags), vec![other, hex]);
        assert!(quoted_event_ids("ただの本文", &[]).is_empty());
    }
}
