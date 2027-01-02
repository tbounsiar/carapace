//! Pasted text as it is sent to the shell, and input split to the core's write limit.

/// Clipboard text made safe to paste into a shell: control characters other than tab and line
/// breaks are dropped. An ESC inside the text could end bracketed paste early (`ESC[201~`) and
/// run the rest as typed input, or send any other escape sequence to the remote program.
pub fn paste_safe(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            let control = (c < '\u{20}' && !matches!(c, '\t' | '\n' | '\r'))
                || ('\u{7f}'..='\u{9f}').contains(&c);
            !control
        })
        .collect()
}

/// The bytes a paste sends: safe text, line breaks as Enter (CR), bracketed when the program
/// asked for it.
pub fn paste_payload(text: &str, bracketed: bool) -> String {
    let text = paste_safe(text).replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        format!("\x1b[200~{text}\x1b[201~")
    } else {
        text
    }
}

/// The bytes that run a command: its paste, then Enter, after the closing bracket.
pub fn run_payload(text: &str, bracketed: bool) -> String {
    let mut payload = paste_payload(text, bracketed);
    payload.push('\r');
    payload
}

/// `text` in pieces of at most `max` bytes, cut on character boundaries.
pub fn chunks(text: &str, max: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut end = rest.len().min(max.max(4));
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (head, tail) = rest.split_at(end);
        out.push(head);
        rest = tail;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_control_characters_but_keeps_tabs_and_line_breaks() {
        assert_eq!(
            paste_safe("a\x1b[201~b\tc\r\nd\x07e\x7f\u{9b}f\u{a0}"),
            "a[201~b\tc\r\ndef\u{a0}"
        );
        assert_eq!(paste_safe("ls\x00 -la\x08"), "ls -la");
        assert_eq!(paste_safe("été ✓"), "été ✓");
    }

    #[test]
    fn line_breaks_become_enter_and_brackets_wrap_when_asked() {
        assert_eq!(
            paste_payload("echo a\necho b\r\n", false),
            "echo a\recho b\r"
        );
        assert_eq!(
            paste_payload("x\x1b[201~y", true),
            "\x1b[200~x[201~y\x1b[201~"
        );
    }

    #[test]
    fn enter_follows_the_closing_bracket() {
        assert_eq!(run_payload("df -h", false), "df -h\r");
        assert_eq!(run_payload("df -h", true), "\x1b[200~df -h\x1b[201~\r");
        assert_eq!(run_payload("a\nb", false), "a\rb\r");
        assert_eq!(run_payload("a\nb", true), "\x1b[200~a\rb\x1b[201~\r");
    }

    #[test]
    fn chunks_respect_the_limit_and_character_boundaries() {
        let text = "aé".repeat(10);
        let parts = chunks(&text, 4);
        assert!(parts.iter().all(|p| p.len() <= 4));
        assert_eq!(parts.concat(), text);
        assert!(chunks("", 4).is_empty());
    }
}
