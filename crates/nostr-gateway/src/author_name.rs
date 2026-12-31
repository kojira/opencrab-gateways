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
}
