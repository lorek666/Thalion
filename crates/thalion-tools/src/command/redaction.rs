/// Filter captured output before the registry makes previews or stores artifacts.
pub(super) fn redact(content: String) -> String {
    let mut filtered = String::new();
    let mut copied = 0;
    for (offset, _) in content.match_indices(['s', 'a', 'A']) {
        if offset < copied
            || content[..offset].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        {
            continue;
        }
        let tail = &content[offset..];
        let (start, end) = if let Some(value) = tail.strip_prefix("sk-") {
            let length = value.bytes().take_while(|&byte| key_byte(byte)).count();
            if length == 0 {
                continue;
            }
            (offset, offset + 3 + length)
        } else if let Some(value) = bearer_value(tail) {
            let length = value
                .bytes()
                .take_while(|&byte| {
                    key_byte(byte) || matches!(byte, b'.' | b'~' | b'+' | b'/' | b'=')
                })
                .count();
            if length == 0 {
                continue;
            }
            let start = content.len() - value.len();
            (start, start + length)
        } else {
            continue;
        };
        filtered.push_str(&content[copied..start]);
        // A one-byte mask also fits when only the first token byte was captured.
        filtered.push('*');
        copied = end;
    }
    if copied == 0 {
        return content;
    }
    filtered.push_str(&content[copied..]);
    filtered
}

fn key_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn bearer_value(text: &str) -> Option<&str> {
    let (name, rest) = text.split_at_checked("Authorization".len())?;
    if !name.eq_ignore_ascii_case("Authorization") {
        return None;
    }
    // Accept a printed HTTP header or its common quoted JSON representation.
    let rest = rest
        .trim_start_matches(['"', '\'', ' ', '\t'])
        .strip_prefix(':')?;
    let rest = rest.trim_start_matches([' ', '\t', '"', '\'']);
    let (scheme, rest) = rest.split_at_checked("Bearer".len())?;
    if !scheme.eq_ignore_ascii_case("Bearer") || !rest.starts_with([' ', '\t']) {
        return None;
    }
    Some(rest.trim_start_matches([' ', '\t']))
}
