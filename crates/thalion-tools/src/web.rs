//! A bounded, HTML-to-text extractor, not a browser or a DOM. The caller
//! supplies at most one complete, size-limited, UTF-8 response. Extraction
//! consumes that input in one pass without any I/O, styling, or link targets.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UnsupportedCharset;

/// For a declared HTML representation, require an unambiguous UTF-8 label
/// if it specifies a charset. Other encoding labels are not transcoded.
pub(crate) fn utf8_content_type(value: &str) -> bool {
    if value.len() > 512 {
        return false;
    }
    let mut charset = false;
    value.split(';').skip(1).all(|pair| {
        let Some((name, value)) = pair.trim().split_once('=') else {
            return false;
        };
        if name.trim().eq_ignore_ascii_case("charset") {
            let first = !charset;
            charset = true;
            first && utf8_label(value)
        } else {
            !name.trim().is_empty() && !value.trim().is_empty()
        }
    })
}

fn utf8_label(value: &str) -> bool {
    let value = value.trim();
    let value = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(value);
    value.eq_ignore_ascii_case("utf-8") || value.eq_ignore_ascii_case("utf8")
}

/// Preserve the first title and article when present, or fall back to visible
/// body text. A very small structural vocabulary is intentional; CSS and
/// browser HTML error recovery are out of scope.
pub(crate) fn extract_article(input: &str) -> Result<String, UnsupportedCharset> {
    if input.as_bytes().contains(&0) {
        return Err(UnsupportedCharset);
    }
    let mut rest = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut title = Text::default();
    let mut visible = Text::default();
    let mut article = Text::default();
    let mut article_depth = 0_usize;
    let mut first_article = true;
    let mut head = false;
    let mut skipped: Option<(String, usize)> = None;

    while !rest.is_empty() {
        let offset = rest.find('<').unwrap_or(rest.len());
        let (text, markup) = rest.split_at(offset);
        rest = markup;
        if !head && skipped.is_none() {
            visible.append(text);
            if article_depth != 0 {
                article.append(text);
            }
        }
        if rest.is_empty() {
            break;
        }
        if let Some(comment) = rest.strip_prefix("<!--") {
            rest = comment.find("-->").map_or("", |end| &comment[end + 3..]);
            continue;
        }
        if !rest
            .as_bytes()
            .get(1)
            .is_some_and(|byte| byte.is_ascii_alphabetic() || matches!(byte, b'/' | b'!' | b'?'))
        {
            if !head && skipped.is_none() {
                visible.append("<");
                if article_depth != 0 {
                    article.append("<");
                }
            }
            rest = &rest[1..];
            continue;
        }
        let (tag, remainder) = take_tag(rest);
        rest = remainder;
        let Some(tag) = tag else { continue };
        let name = tag.name.to_ascii_lowercase();
        if !tag.end
            && matches!(
                name.as_str(),
                "script"
                    | "style"
                    | "title"
                    | "textarea"
                    | "iframe"
                    | "noscript"
                    | "noembed"
                    | "noframes"
                    | "xmp"
            )
        {
            let Some((raw, remainder)) = raw_text(rest, &name) else {
                break;
            };
            if name == "title"
                && title.value.is_empty()
                && skipped.is_none()
                && !raw.contains('<')
                && !explicitly_hidden(tag.attrs)
            {
                title.append(raw);
            }
            rest = remainder;
            continue;
        }
        if name == "plaintext" && !tag.end {
            break;
        }
        // A declared incompatible charset closes the read even if the
        // corresponding markup would not contribute visible article text.
        if name == "meta" && !tag.end {
            check_meta(tag.attrs)?;
            continue;
        }
        let container = takes_contents(&name, tag.attrs);
        if let Some((excluded, depth)) = &mut skipped {
            if excluded == &name {
                if tag.end {
                    *depth -= 1;
                    if *depth == 0 {
                        skipped = None;
                    }
                } else if container {
                    *depth += 1;
                }
            }
            continue;
        }
        if !tag.end
            && container
            && (matches!(
                name.as_str(),
                "template" | "nav" | "aside" | "footer" | "svg" | "math" | "object"
            ) || explicitly_hidden(tag.attrs))
        {
            // Count nested elements with this same name so a descendant's
            // closing tag cannot reveal the rest of the excluded container.
            skipped = Some((name, 1));
            continue;
        }
        match name.as_str() {
            "head" => head = !tag.end,
            "body" if !tag.end => head = false,
            _ if head => {}
            "article" if !tag.end && (first_article || article_depth != 0) => {
                first_article = false;
                article_depth += 1;
                visible.separate(Gap::Paragraph);
                article.separate(Gap::Paragraph);
            }
            "article" if tag.end && article_depth != 0 => {
                article_depth -= 1;
                visible.separate(Gap::Paragraph);
            }
            _ => {
                let gap = match name.as_str() {
                    "br" | "li" | "tr" => Gap::Line,
                    "p" | "section" | "article" | "main" | "div" | "blockquote" | "pre" | "h1"
                    | "h2" | "h3" | "h4" | "h5" | "h6" | "hr" => Gap::Paragraph,
                    _ => Gap::None,
                };
                visible.separate(gap);
                if article_depth != 0 {
                    article.separate(gap);
                }
            }
        }
    }

    let body = if article.value.is_empty() {
        visible.value
    } else {
        article.value
    };
    match (title.value.is_empty(), body.is_empty()) {
        (true, _) => Ok(body),
        (_, true) => Ok(title.value),
        _ => Ok(format!("{}\n\n{body}", title.value)),
    }
}

struct Tag<'a> {
    name: &'a str,
    end: bool,
    attrs: &'a str,
}

/// Consume one quoted tag (including any attributes); a new opening boundary
/// outside quotes discards only the incomplete tag, without rescanning text.
fn take_tag(markup: &str) -> (Option<Tag<'_>>, &str) {
    let mut quote = None;
    for (i, byte) in markup.bytes().enumerate().skip(1) {
        match (quote, byte) {
            (Some(open), b) if b == open => quote = None,
            (Some(_), _) => {}
            (_, b'\'' | b'"') => quote = Some(byte),
            (_, b'<') => return (None, &markup[i..]),
            (_, b'>') => {
                let inner = &markup[1..i];
                let end = inner.starts_with('/');
                let inner = inner.trim_start_matches('/');
                let name_len = inner
                    .bytes()
                    .take_while(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b':' | b'_')
                    })
                    .count();
                let remainder = &markup[i + 1..];
                if name_len == 0 {
                    return (None, remainder);
                }
                let (name, attrs) = inner.split_at(name_len);
                return (Some(Tag { name, end, attrs }), remainder);
            }
            _ => {}
        }
    }
    (None, "")
}

fn raw_text<'a>(text: &'a str, name: &str) -> Option<(&'a str, &'a str)> {
    for (start, pair) in text.as_bytes().windows(2).enumerate() {
        if pair != b"</" {
            continue;
        }
        let tail = &text.as_bytes()[start + 2..];
        if tail.len() > name.len()
            && tail[..name.len()].eq_ignore_ascii_case(name.as_bytes())
            && (tail[name.len()].is_ascii_whitespace() || matches!(tail[name.len()], b'>' | b'/'))
        {
            let (end, remainder) = take_tag(&text[start..]);
            return end
                .filter(|tag| tag.end && tag.name.eq_ignore_ascii_case(name))
                .map(|_| (&text[..start], remainder));
        }
    }
    None
}

fn takes_contents(name: &str, attrs: &str) -> bool {
    if matches!(name, "svg" | "math") {
        return !attrs.trim_end().ends_with('/');
    }
    !matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn explicitly_hidden(attrs: &str) -> bool {
    Attributes(attrs).any(|(name, value)| {
        name.eq_ignore_ascii_case("hidden")
            || (name.eq_ignore_ascii_case("aria-hidden")
                && value.trim().eq_ignore_ascii_case("true"))
    })
}

fn check_meta(raw: &str) -> Result<(), UnsupportedCharset> {
    let mut content_type = false;
    let mut utf8 = true;
    for (name, value) in Attributes(raw) {
        if name.eq_ignore_ascii_case("charset") && !utf8_label(value) {
            return Err(UnsupportedCharset);
        }
        if name.eq_ignore_ascii_case("http-equiv")
            && value.trim().eq_ignore_ascii_case("content-type")
        {
            content_type = true;
        }
        if name.eq_ignore_ascii_case("content") {
            utf8 &= utf8_content_type(value);
        }
    }
    if content_type && !utf8 {
        return Err(UnsupportedCharset);
    }
    Ok(())
}

struct Attributes<'a>(&'a str);

impl<'a> Iterator for Attributes<'a> {
    type Item = (&'a str, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let raw = self
                .0
                .trim_start_matches(|ch: char| ch.is_ascii_whitespace() || ch == '/');
            if raw.is_empty() {
                return None;
            }
            let end = raw
                .find(|ch: char| ch.is_ascii_whitespace() || matches!(ch, '=' | '/'))
                .unwrap_or(raw.len());
            if end == 0 {
                self.0 = &raw[1..];
                continue;
            }
            let (name, rest) = raw.split_at(end);
            let Some(value) = rest.trim_start().strip_prefix('=') else {
                self.0 = rest;
                return Some((name, ""));
            };
            let value = value.trim_start();
            let (value, tail) = match value.as_bytes().first() {
                Some(quote @ (b'"' | b'\'')) => value[1..]
                    .split_once(char::from(*quote))
                    .unwrap_or((&value[1..], "")),
                _ => {
                    let end = value.find(char::is_whitespace).unwrap_or(value.len());
                    value.split_at(end)
                }
            };
            self.0 = tail;
            return Some((name, value));
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Gap {
    #[default]
    None,
    Space,
    Line,
    Paragraph,
}

#[derive(Default)]
struct Text {
    value: String,
    pending: Gap,
}

impl Text {
    fn separate(&mut self, gap: Gap) {
        self.pending = self.pending.max(gap);
    }

    fn append(&mut self, mut text: &str) {
        while let Some(raw) = text.chars().next() {
            let (ch, len) = entity(text).unwrap_or((raw, raw.len_utf8()));
            text = &text[len..];
            if ch.is_whitespace() {
                self.separate(Gap::Space);
            } else if !ch.is_control()
                && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                if !self.value.is_empty() {
                    self.value.push_str(match self.pending {
                        Gap::None => "",
                        Gap::Space => " ",
                        Gap::Line => "\n",
                        Gap::Paragraph => "\n\n",
                    });
                }
                self.pending = Gap::None;
                self.value.push(ch);
            }
        }
    }
}

fn entity(input: &str) -> Option<(char, usize)> {
    let tail = input.strip_prefix('&')?;
    let end = tail.bytes().take(12).position(|byte| byte == b';')?;
    let name = &tail[..end];
    let ch = match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        _ => {
            let code = name.strip_prefix('#')?;
            let value = if let Some(hex) = code.strip_prefix(['x', 'X']) {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                code.parse().ok()?
            };
            char::from_u32(value)?
        }
    };
    Some((ch, end + 2))
}

#[cfg(test)]
mod tests;
