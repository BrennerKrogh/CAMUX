//! Pull request descriptions are GitHub-flavored Markdown with some HTML in
//! it (template comments, `<img>` tags from pasted screenshots, `<details>`
//! blocks). The Markdown viewer prints HTML as text, so the common tags are
//! turned into Markdown first and the rest are dropped.

/// Tags handled here. Anything else that looks like a tag (`Vec<String>`
/// written outside backticks) is left as text.
const KNOWN_TAGS: &[&str] = &[
    "a", "b", "blockquote", "br", "center", "code", "del", "details", "div", "em", "h1", "h2",
    "h3", "h4", "h5", "h6", "hr", "i", "img", "ins", "kbd", "li", "ol", "p", "picture", "pre",
    "s", "source", "span", "strong", "sub", "summary", "sup", "table", "tbody", "td", "th",
    "thead", "tr", "u", "ul", "video",
];

/// `body` with HTML comments removed, HTML tags turned into Markdown, and
/// `#123` references and bare URLs made into links, as GitHub shows them.
/// Code blocks and inline code are left exactly as written.
pub fn prepare(body: &str, repo: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut in_fence: Option<String> = None;
    let mut in_comment = false;
    // Links opened by `<a href>` and not yet closed.
    let mut links: Vec<String> = Vec::new();

    for line in body.lines() {
        let trimmed = line.trim_start();
        if let Some(fence) = &in_fence {
            out.push_str(line);
            out.push('\n');
            if trimmed.starts_with(fence.as_str()) {
                in_fence = None;
            }
            continue;
        }
        if !in_comment && (trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
            let marker: String = trimmed
                .chars()
                .take_while(|ch| *ch == '`' || *ch == '~')
                .collect();
            in_fence = Some(marker);
            out.push_str(line);
            out.push('\n');
            continue;
        }

        let mut text = String::new();
        let mut rest = line;
        while !rest.is_empty() {
            if in_comment {
                match rest.find("-->") {
                    Some(end) => {
                        rest = &rest[end + 3..];
                        in_comment = false;
                    }
                    None => rest = "",
                }
                continue;
            }
            if let Some(after) = rest.strip_prefix("<!--") {
                in_comment = true;
                rest = after;
                continue;
            }
            if rest.starts_with('`') {
                // Inline code: copy up to the matching run of backticks.
                let ticks = rest.chars().take_while(|ch| *ch == '`').count();
                let fence = &rest[..ticks];
                match rest[ticks..].find(fence) {
                    Some(end) => {
                        let stop = ticks + end + ticks;
                        text.push_str(&rest[..stop]);
                        rest = &rest[stop..];
                    }
                    None => {
                        text.push_str(rest);
                        rest = "";
                    }
                }
                continue;
            }
            if rest.starts_with('<')
                && let Some((tag, length)) = parse_tag(rest)
            {
                text.push_str(&convert(&tag, &mut links));
                rest = &rest[length..];
                continue;
            }
            let next = rest
                .char_indices()
                .skip(1)
                .find(|(_, ch)| matches!(ch, '<' | '`'))
                .map_or(rest.len(), |(index, _)| index);
            link_references(&rest[..next], repo, &mut text);
            rest = &rest[next..];
        }

        // A line that held only a comment or tags disappears, instead of
        // leaving a blank line that would split a paragraph or list.
        if text.trim().is_empty() && !line.trim().is_empty() {
            continue;
        }
        out.push_str(&text);
        out.push('\n');
    }
    out
}

struct Tag {
    name: String,
    closing: bool,
    attributes: String,
}

impl Tag {
    fn attribute(&self, key: &str) -> Option<String> {
        let mut rest = self.attributes.as_str();
        while let Some(at) = rest.find(key) {
            let before = rest[..at].chars().last();
            let after = rest[at + key.len()..].trim_start();
            rest = &rest[at + key.len()..];
            if before.is_some_and(|ch| !ch.is_whitespace()) {
                continue;
            }
            let Some(value) = after.strip_prefix('=') else {
                continue;
            };
            let value = value.trim_start();
            let quote = value.chars().next()?;
            return if quote == '"' || quote == '\'' {
                let value = &value[1..];
                Some(value[..value.find(quote)?].to_owned())
            } else {
                Some(
                    value
                        .split(|ch: char| ch.is_whitespace() || ch == '>')
                        .next()?
                        .to_owned(),
                )
            };
        }
        None
    }
}

/// A known HTML tag at the start of `text`, and how many bytes it takes.
fn parse_tag(text: &str) -> Option<(Tag, usize)> {
    let end = text.find('>')?;
    let inner = text[1..end].trim();
    let (closing, inner) = match inner.strip_prefix('/') {
        Some(inner) => (true, inner),
        None => (false, inner),
    };
    let name: String = inner
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    if !KNOWN_TAGS.contains(&name.as_str()) {
        return None;
    }
    let attributes = inner[name.len()..].trim_end_matches('/').to_owned();
    Some((
        Tag {
            name,
            closing,
            attributes,
        },
        end + 1,
    ))
}

fn convert(tag: &Tag, links: &mut Vec<String>) -> String {
    match (tag.name.as_str(), tag.closing) {
        ("img", false) | ("source", false) | ("video", false) => {
            let Some(source) = tag.attribute("src").or_else(|| tag.attribute("srcset")) else {
                return String::new();
            };
            let alt = tag.attribute("alt").unwrap_or_default();
            if tag.name == "video" {
                format!("[{}]({source})", if alt.is_empty() { "Video" } else { &alt })
            } else {
                format!("![{alt}]({source})")
            }
        }
        ("br", _) => "  \n".to_owned(),
        ("hr", false) => "\n\n---\n\n".to_owned(),
        ("a", false) => match tag.attribute("href") {
            Some(href) => {
                links.push(href);
                "[".to_owned()
            }
            None => String::new(),
        },
        ("a", true) => links
            .pop()
            .map(|href| format!("]({href})"))
            .unwrap_or_default(),
        ("summary", false) => "**".to_owned(),
        ("summary", true) => "**\n\n".to_owned(),
        ("b" | "strong", _) => "**".to_owned(),
        ("i" | "em", _) => "*".to_owned(),
        ("del" | "s", _) => "~~".to_owned(),
        ("code" | "kbd", _) => "`".to_owned(),
        ("p" | "div" | "details" | "blockquote" | "table" | "ul" | "ol", true) => "\n".to_owned(),
        ("li", false) => "- ".to_owned(),
        ("tr", true) => "\n".to_owned(),
        ("td" | "th", true) => " ".to_owned(),
        _ => String::new(),
    }
}

/// Copies `plain` (text outside code and tags) to `out`, turning `#123`
/// into a link to that issue or pull request and bare `https://` addresses
/// into links. Text already inside Markdown link syntax is left alone.
fn link_references(plain: &str, repo: &str, out: &mut String) {
    let mut previous: Option<char> = out.chars().last();
    let mut rest = plain;
    while let Some(ch) = rest.chars().next() {
        let starts_word = previous.is_none_or(|before| before.is_whitespace() || before == '(');
        let inside_link = matches!(previous, Some('[' | '<')) || out.ends_with("](");
        if starts_word && !inside_link && ch == '#' {
            let digits: String = rest[1..].chars().take_while(char::is_ascii_digit).collect();
            let after = rest[1 + digits.len()..].chars().next();
            if !digits.is_empty() && after.is_none_or(|next| !next.is_alphanumeric()) {
                out.push_str(&format!(
                    "[#{digits}](https://github.com/{repo}/issues/{digits})"
                ));
                rest = &rest[1 + digits.len()..];
                previous = Some(')');
                continue;
            }
        }
        if !inside_link
            && previous.is_none_or(|before| before.is_whitespace())
            && (rest.starts_with("https://") || rest.starts_with("http://"))
        {
            let end = rest
                .find(|c: char| c.is_whitespace() || c == '<' || c == '>')
                .unwrap_or(rest.len());
            // Sentence punctuation after an address is not part of it.
            let url = rest[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
            out.push_str(&format!("<{url}>"));
            rest = &rest[url.len()..];
            previous = Some('>');
            continue;
        }
        out.push(ch);
        previous = Some(ch);
        rest = &rest[ch.len_utf8()..];
    }
}
