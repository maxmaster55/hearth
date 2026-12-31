//! The little Markdown a store writes about an app, as markup: headings,
//! lists, tables, code, bold and links. The text comes from outside, so all
//! of it is escaped and only web addresses become links.

use crate::dom::esc;

/// What the lines being read add up to so far.
enum Block {
    None,
    Text(Vec<String>),
    /// `first` is the first item's number, in a numbered list.
    List { first: Option<u32>, items: Vec<String> },
    Table(Vec<Vec<String>>),
    Code(Vec<String>),
}

pub(crate) fn markup(text: &str) -> String {
    let text = ["<br>", "<br/>", "<br />"]
        .iter()
        .fold(text.to_owned(), |text, tag| text.replace(tag, "\n"));
    let mut out = String::new();
    let mut block = Block::None;
    for raw in text.lines() {
        let indented = raw.starts_with([' ', '\t']);
        let line = raw.trim();
        if let Block::Code(lines) = &mut block {
            if line.starts_with("```") {
                close(&mut block, &mut out);
            } else {
                lines.push(raw.trim_end().to_owned());
            }
            continue;
        }
        // With its end on the same line it is code within a line.
        if line.strip_prefix("```").is_some_and(|rest| !rest.contains('`')) {
            close(&mut block, &mut out);
            block = Block::Code(Vec::new());
            continue;
        }
        // A rule between two parts says nothing by itself.
        if line.is_empty() || rule(line) {
            close(&mut block, &mut out);
            continue;
        }
        let line = line.strip_prefix("> ").unwrap_or(line);
        if let Some(heading) = heading(line) {
            close(&mut block, &mut out);
            out.push_str(&format!("<h3>{}</h3>", inline(heading)));
        } else if line.starts_with('|') {
            if !matches!(block, Block::Table(_)) {
                close(&mut block, &mut out);
                block = Block::Table(Vec::new());
            }
            if let Block::Table(rows) = &mut block {
                rows.push(cells(line));
            }
        } else if let Some((number, item)) = item(line) {
            if !matches!(&block, Block::List { first, .. } if first.is_some() == number.is_some()) {
                close(&mut block, &mut out);
                block = Block::List { first: number, items: Vec::new() };
            }
            if let Block::List { items, .. } = &mut block {
                items.push(inline(item));
            }
        } else {
            match &mut block {
                Block::Text(lines) => lines.push(inline(line)),
                // More of the item above it.
                Block::List { items, .. } if indented => {
                    if let Some(last) = items.last_mut() {
                        last.push_str(&format!("<br>{}", inline(line)));
                    }
                }
                _ => {
                    close(&mut block, &mut out);
                    block = Block::Text(vec![inline(line)]);
                }
            }
        }
    }
    close(&mut block, &mut out);
    out
}

/// Writes the block that has just ended.
fn close(block: &mut Block, out: &mut String) {
    match std::mem::replace(block, Block::None) {
        Block::None => {}
        Block::Text(lines) => {
            // A picture on a line of its own leaves nothing.
            if lines.iter().any(|line| !line.is_empty()) {
                out.push_str(&format!("<p>{}</p>", lines.join("<br>")));
            }
        }
        Block::List { first, items } => {
            let tag = if first.is_some() { "ol" } else { "ul" };
            // Something between two steps does not start the count again.
            let start = match first {
                Some(number) if number != 1 => format!(r#" start="{number}""#),
                _ => String::new(),
            };
            let items: String = items.iter().map(|item| format!("<li>{item}</li>")).collect();
            out.push_str(&format!("<{tag}{start}>{items}</{tag}>"));
        }
        Block::Table(rows) => out.push_str(&table(&rows)),
        Block::Code(lines) => out.push_str(&format!("<pre>{}</pre>", esc(&lines.join("\n")))),
    }
}

fn rule(line: &str) -> bool {
    line.len() >= 3 && ['-', '*', '_'].iter().any(|&mark| line.chars().all(|c| c == mark))
}

fn heading(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches('#');
    let level = line.len() - rest.len();
    let text = rest.strip_prefix(' ')?.trim();
    ((1..=6).contains(&level) && !text.is_empty()).then_some(text)
}

/// The text of a list item, and its number if it has one.
fn item(line: &str) -> Option<(Option<u32>, &str)> {
    if let Some(text) = ["- ", "* ", "+ ", "• "].iter().find_map(|mark| line.strip_prefix(mark)) {
        return Some((None, text.trim()));
    }
    let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
    let digits = line.len() - rest.len();
    let text = rest.strip_prefix(". ").or(rest.strip_prefix(") "))?;
    let number = line[..digits].parse().ok().filter(|_| digits <= 2)?;
    Some((Some(number), text.trim()))
}

fn cells(line: &str) -> Vec<String> {
    let line = line.trim_matches('|');
    line.split('|').map(|cell| cell.trim().to_owned()).collect()
}

fn table(rows: &[Vec<String>]) -> String {
    // `|---|:--:|` marks the row above it as the head.
    let ruled = |row: &Vec<String>| {
        let mark = |cell: &String| cell.contains('-') && cell.chars().all(|c| matches!(c, '-' | ':'));
        row.iter().all(mark)
    };
    let headed = rows.get(1).is_some_and(ruled);
    let mut out = String::from("<table>");
    for (i, row) in rows.iter().enumerate() {
        if ruled(row) {
            continue;
        }
        let tag = if headed && i == 0 { "th" } else { "td" };
        // A head with nothing in it is only there because Markdown wants one.
        if tag == "th" && row.iter().all(String::is_empty) {
            continue;
        }
        let row: String = row.iter().map(|cell| format!("<{tag}>{}</{tag}>", inline(cell))).collect();
        out.push_str(&format!("<tr>{row}</tr>"));
    }
    out + "</table>"
}

/// Code, bold, slanted words and links within a line.
fn inline(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if let Some((markup, after)) = span(rest, out.chars().last()) {
            out.push_str(&markup);
            rest = after;
            continue;
        }
        let mut len = c.len_utf8();
        let mut shown = &rest[..len];
        // `\_` is an underscore that means nothing.
        if c == '\\' && rest[1..].starts_with(|next: char| next.is_ascii_punctuation()) {
            shown = &rest[1..2];
            len = 2;
        }
        out.push_str(&esc(shown));
        rest = &rest[len..];
    }
    out
}

/// The markup of what `text` starts with, if that is more than a character,
/// and what is left after it. `before` is the character it follows.
fn span(text: &str, before: Option<char>) -> Option<(String, &str)> {
    if text.starts_with('`') {
        // As many as it starts with end it.
        let marks = &text[..text.len() - text.trim_start_matches('`').len()];
        let (code, after) = text[marks.len()..].split_once(marks)?;
        let code = code.trim();
        return (!code.is_empty()).then(|| (format!("<code>{}</code>", esc(code)), after));
    }
    if let Some(mark) = ["**", "__"].into_iter().find(|mark| text.starts_with(mark)) {
        let (bold, after) = text[2..].split_once(mark)?;
        if bold.is_empty() {
            return None;
        }
        return Some((format!("<b>{}</b>", inline(bold)), after));
    }
    if text.starts_with("![") || text.starts_with('[') {
        let picture = text.starts_with('!');
        let (name, after) = text.trim_start_matches('!')[1..].split_once("](")?;
        let (to, after) = after.split_once(')')?;
        // An address may have a title after it.
        let to = to.split_whitespace().next().unwrap_or("");
        let markup = match (picture, address(to)) {
            (true, _) => String::new(),
            (false, Some(_)) => link(to, &inline_plain(name)),
            (false, None) => inline_plain(name),
        };
        return Some((markup, after));
    }
    if before.is_some_and(char::is_alphanumeric) {
        return None;
    }
    if let Some(rest) = text.strip_prefix('*') {
        let (leaning, after) = rest.split_once('*')?;
        let word = !leaning.is_empty() && leaning.trim() == leaning && !after.starts_with(char::is_alphanumeric);
        return word.then(|| (format!("<em>{}</em>", inline(leaning)), after));
    }
    let url = address(text)?;
    Some((link(url, &esc(url)), &text[url.len()..]))
}

/// The words of a link: bold and code, but no link in a link.
fn inline_plain(name: &str) -> String {
    esc(&name.replace(['`', '*'], ""))
}

/// The web address `text` starts with. What ends the sentence around it is
/// not part of it.
fn address(text: &str) -> Option<&str> {
    let host = text.strip_prefix("https://").or(text.strip_prefix("http://"))?;
    if !host.starts_with(|c: char| c.is_alphanumeric() || c == '[') {
        return None;
    }
    let ends = |c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`' | ')' | '|' | '*') || !c.is_ascii();
    let end = text.find(ends).unwrap_or(text.len());
    Some(text[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', '\'']))
}

/// `words` are markup already.
pub(crate) fn link(url: &str, words: &str) -> String {
    format!(r#"<a href="{}" target="_blank" rel="noopener noreferrer">{words}</a>"#, esc(url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stores_tips_become_a_page() {
        let tips = "### Default Account\n| Username | Password |\n| --- | --- |\n| `admin` | `casaos` |\n\nChange it **soon**.\nThen log in.\n1. Open it\n2. Log in\n   twice\n- One\n* Two";
        assert_eq!(
            markup(tips),
            "<h3>Default Account</h3><table><tr><th>Username</th><th>Password</th></tr><tr><td><code>admin</code></td><td><code>casaos</code></td></tr></table><p>Change it <b>soon</b>.<br>Then log in.</p><ol><li>Open it</li><li>Log in<br>twice</li></ol><ul><li>One</li><li>Two</li></ul>"
        );
        assert_eq!(markup("| | |\n|-|-|\n| a | b |"), "<table><tr><td>a</td><td>b</td></tr></table>");
        assert_eq!(markup("```bash\na < b\n  **c**\n```\nafter"), "<pre>a &lt; b\n  **c**</pre><p>after</p>");
        assert_eq!(markup("one<br>two\n\n---\nthree"), "<p>one<br>two</p><p>three</p>");
        assert_eq!(markup(""), "");
    }

    #[test]
    fn steps_keep_their_numbers_and_commands_their_place() {
        assert_eq!(
            markup("1. Go\n```cd /DATA```\n2. Then `run`\n\n- a\n3. End"),
            r#"<ol><li>Go</li></ol><p><code>cd /DATA</code></p><ol start="2"><li>Then <code>run</code></li></ol><ul><li>a</li></ul><ol start="3"><li>End</li></ol>"#
        );
        assert_eq!(markup("``qemu`` and ``a`b``"), "<p><code>qemu</code> and <code>a`b</code></p>");
        assert_eq!(markup("a `` b"), "<p>a `` b</p>");
    }

    #[test]
    fn only_web_addresses_become_links() {
        let to = |url: &str, words: &str| format!(r#"<p><a href="{url}" target="_blank" rel="noopener noreferrer">{words}</a></p>"#);
        assert_eq!(markup("[the `site`](https://a.example/x?y=1&z=2)"), to("https://a.example/x?y=1&amp;z=2", "the site"));
        assert_eq!(markup("https://a.example/x"), to("https://a.example/x", "https://a.example/x"));
        assert_eq!(markup("See https://a.example."), format!("<p>See {}.</p>", link("https://a.example", "https://a.example")));
        assert_eq!(markup("[x](javascript:alert(1))"), "<p>x)</p>");
        assert_eq!(markup("http://<your-ip>:8080"), "<p>http://&lt;your-ip&gt;:8080</p>");
        assert_eq!(markup("![logo](https://a.example/x.png)"), "");
    }

    #[test]
    fn nothing_from_outside_is_markup() {
        assert_eq!(markup("<img src=x onerror=alert(1)>"), "<p>&lt;img src=x onerror=alert(1)&gt;</p>");
        assert_eq!(markup("`<b>` **<i>** # <u>"), "<p><code>&lt;b&gt;</code> <b>&lt;i&gt;</b> # &lt;u&gt;</p>");
        assert_eq!(markup("### <script>\n- <a>\n| <td> |"), "<h3>&lt;script&gt;</h3><ul><li>&lt;a&gt;</li></ul><table><tr><td>&lt;td&gt;</td></tr></table>");
        let sly = markup(r#"https://a.example/"onmouseover="x"#);
        assert!(!sly.contains(r#""onmouseover"#), "{sly}");
    }

    #[test]
    fn what_is_not_closed_is_shown_as_it_is() {
        assert_eq!(markup("2 * 3 ** 4 ` [a] (b"), "<p>2 * 3 ** 4 ` [a] (b</p>");
        assert_eq!(markup("*FAQ* 2*3*4 * a *"), "<p><em>FAQ</em> 2*3*4 * a *</p>");
        assert_eq!(markup(r"a\_b \ c"), r"<p>a_b \ c</p>");
        assert_eq!(markup("```\nopen"), "<pre>open</pre>");
        assert_eq!(markup("é [à](ü) ** é"), "<p>é à ** é</p>");
    }
}
