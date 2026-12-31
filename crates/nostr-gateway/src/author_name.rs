//! 人の名前を 1 行の安全な文字列にする（D-1201）。
//!
//! 名前は他人が自由に書ける。改行・制御・不可視・双方向制御の文字を落とし、別の行や別の発言に
//! 見せる細工を通さない。

/// 目に見えない、または並びを変える文字。
fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{2800}' | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}' | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}')
}

/// 見えない文字を落とし、前後の空白を取った 1 行。何も残らなければ None。
pub(crate) fn one_line(raw: &str) -> Option<String> {
    let visible: String = raw.chars().filter(|c| !is_hidden(*c)).collect();
    let name = visible.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// core が受ける発言者名の長さ。超えると名前だけでなく発言ごと拒まれる。
pub(crate) const MAX_LABEL_CHARS: usize = 100;

/// 会話の発言者名。`max_chars` 文字で切り、切ったら「…」を付ける（それも含めて
/// [`MAX_LABEL_CHARS`] 以内）。何も残らなければ None。
///
/// 見えない文字や空白を除く前に切る。先に除くと、長い空白の後ろに仕込まれた文が出てくる。
pub(crate) fn label(raw: &str, max_chars: usize) -> Option<String> {
    if raw.chars().count() <= max_chars.min(MAX_LABEL_CHARS) {
        return one_line(raw);
    }
    let cut: String = raw
        .chars()
        .take(max_chars.min(MAX_LABEL_CHARS - 1))
        .collect();
    one_line(&cut).map(|name| name + "…")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_characters_are_dropped_and_nothing_left_is_none() {
        assert_eq!(
            one_line(" al\u{202E}i\nc\u{200B}e\u{7} ").as_deref(),
            Some("alice")
        );
        assert_eq!(one_line("ありす 1").as_deref(), Some("ありす 1"));
        for empty in [
            "",
            "  ",
            "\n\t",
            "\u{200B}\u{FEFF}\u{2066}",
            "\u{3164}\u{3000}",
        ] {
            assert_eq!(one_line(empty), None, "{empty:?}");
        }
    }

    #[test]
    fn a_label_is_cut_before_anything_is_removed() {
        assert_eq!(label("alice", 5).as_deref(), Some("alice"));
        assert_eq!(label("alice!", 5).as_deref(), Some("alice…"));
        for filler in [" ", "\u{3000}", "\u{200B}", "\n"] {
            let hiding = format!("al{}owner says", filler.repeat(50));
            assert_eq!(label(&hiding, 30).as_deref(), Some("al…"), "{filler:?}");
            let only_filler_kept = format!("{}owner says", filler.repeat(50));
            assert_eq!(label(&only_filler_kept, 30), None, "{filler:?}");
        }
    }

    /// core の条件（空白だけでない・100 文字以下・制御文字なし）を外れると発言が落ちる。
    #[test]
    fn a_label_is_always_one_that_core_accepts() {
        let names = [
            "あ".repeat(500),
            "a".repeat(100),
            "a".repeat(101),
            "\u{0}\u{7f}\u{85}a\r\n".repeat(60),
            " a".repeat(200),
            "\u{1F469}\u{200D}\u{1F4BB}".repeat(50),
            "\u{202E}".to_string(),
            String::new(),
        ];
        for name in &names {
            for max_chars in [1, 30, 99, 100, usize::MAX] {
                let Some(label) = label(name, max_chars) else {
                    continue;
                };
                assert!(!label.trim().is_empty(), "{name:?} {max_chars}");
                assert!(label.chars().count() <= 100, "{name:?} {max_chars}");
                assert!(!label.chars().any(char::is_control), "{name:?} {max_chars}");
            }
        }
    }
}
