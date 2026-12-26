//! Markdown in replies: as HTML for the page, and as rows for the terminal.
//! What a model writes is only ever text: its own HTML is shown, not run.

use crate::{
    code,
    text::{self, fg, prefix, row, width, wrap, Row, Style, DIM, FG, LINK, OK, USER, WARN},
};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd, TextMergeStream};
use std::iter::Peekable;

/// Quotes and lists deeper than this are shown as they were written.
const DEEP: usize = 24;

fn events(s: &str) -> impl Iterator<Item = Event<'_>> {
    TextMergeStream::new(Parser::new_ext(s, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS))
}

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out += "&amp;",
            '<' => out += "&lt;",
            '>' => out += "&gt;",
            '"' => out += "&quot;",
            c => out.push(c),
        }
    }
    out
}

/// Splits text at the bare web addresses in it: (is one, piece).
fn links(s: &str) -> Vec<(bool, &str)> {
    let (mut out, mut at, mut from) = (vec![], 0, 0);
    while let Some(i) = s[from..].find("http").map(|i| from + i) {
        let u = &s[i..];
        let n = ["https://", "http://"].iter().find(|p| u.starts_with(**p)).map_or(0, |p| p.len());
        let mut end = u.find(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | '`')).unwrap_or(u.len());
        // The full stop after an address is the sentence's, and so is a
        // bracket it does not open.
        while let Some(c) = u[..end].chars().next_back() {
            let open = u[..end].matches('(').count() >= u[..end].matches(')').count();
            if !(matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' | '_') || c == ')' && !open) {
                break;
            }
            end -= c.len_utf8();
        }
        if n == 0 || end <= n || s[..i].ends_with(char::is_alphanumeric) {
            from = i + 4;
            continue;
        }
        if at < i {
            out.push((false, &s[at..i]));
        }
        out.push((true, &u[..end]));
        (at, from) = (i + end, i + end);
    }
    if at < s.len() {
        out.push((false, &s[at..]));
    }
    out
}

fn level(l: HeadingLevel) -> usize {
    l as usize
}

/// s as HTML that can do nothing: no scripts, no images to load, and links
/// to web pages and mail only.
pub fn html(s: &str) -> String {
    let mut out = String::new();
    let (mut in_link, mut head, mut col) = (0, false, 0);
    let mut aligns: Vec<Alignment> = vec![];
    let mut fence: Option<(String, String)> = None; // language, text so far
    let mut open: Vec<bool> = vec![]; // whether each link got its <a>
    for e in events(s) {
        match e {
            Event::Text(t) if fence.is_some() => {
                if let Some((_, code)) = &mut fence {
                    *code += &t;
                }
            }
            Event::Text(t) if in_link > 0 => out += &escape(&t),
            Event::Text(t) => {
                for (is, p) in links(&t) {
                    let p = escape(p);
                    out += &if is { format!("<a href=\"{p}\">{p}</a>") } else { p };
                }
            }
            Event::Code(t) => out += &format!("<code>{}</code>", escape(&t)),
            Event::Html(t) | Event::InlineHtml(t) => out += &escape(&t),
            Event::SoftBreak => out.push('\n'),
            Event::HardBreak => out += "<br>\n",
            Event::Rule => out += "<hr>\n",
            Event::TaskListMarker(on) => out += &format!("<input {}disabled type=\"checkbox\"> ", if on { "checked " } else { "" }),
            Event::Start(t) => match t {
                Tag::Paragraph | Tag::HtmlBlock => out += "<p>",
                Tag::Heading { level: l, .. } => out += &format!("<h{}>", level(l)),
                Tag::BlockQuote(_) => out += "<blockquote>\n",
                Tag::CodeBlock(k) => {
                    let lang = match &k {
                        CodeBlockKind::Fenced(l) => l.split([' ', ',', '{']).next().unwrap_or(""),
                        CodeBlockKind::Indented => "",
                    };
                    fence = Some((lang.into(), String::new()));
                }
                Tag::List(None) => out += "<ul>\n",
                Tag::List(Some(1)) => out += "<ol>\n",
                Tag::List(Some(n)) => out += &format!("<ol start=\"{n}\">\n"),
                Tag::Item => out += "<li>",
                Tag::Table(a) => {
                    aligns = a;
                    out += "<table>\n";
                }
                Tag::TableHead => {
                    (head, col) = (true, 0);
                    out += "<thead>\n<tr>\n";
                }
                Tag::TableRow => {
                    col = 0;
                    out += "<tr>\n";
                }
                Tag::TableCell => {
                    let a = match aligns.get(col) {
                        Some(Alignment::Left) => " align=\"left\"",
                        Some(Alignment::Center) => " align=\"center\"",
                        Some(Alignment::Right) => " align=\"right\"",
                        _ => "",
                    };
                    col += 1;
                    out += &format!("<{}{a}>", if head { "th" } else { "td" });
                }
                Tag::Emphasis => out += "<em>",
                Tag::Strong => out += "<strong>",
                Tag::Strikethrough => out += "<del>",
                Tag::Link { dest_url, .. } => {
                    let to = dest_url.to_lowercase();
                    let ok = ["http://", "https://", "mailto:"].iter().any(|p| to.starts_with(p));
                    if ok {
                        out += &format!("<a href=\"{}\">", escape(&dest_url));
                    }
                    open.push(ok);
                    in_link += 1;
                }
                // Loading one would tell its server what the model put in
                // the address.
                Tag::Image { .. } => {
                    in_link += 1;
                    out += "<span class=\"nr-img\">[image: ";
                }
                _ => {}
            },
            Event::End(t) => match t {
                TagEnd::Paragraph | TagEnd::HtmlBlock => out += "</p>\n",
                TagEnd::Heading(l) => out += &format!("</h{}>\n", level(l)),
                TagEnd::BlockQuote(_) => out += "</blockquote>\n",
                TagEnd::CodeBlock => {
                    let (lang, src) = fence.take().unwrap_or_default();
                    out += &format!(
                        "<div class=\"nr-code\"><div class=\"nr-code-head\"><span>{}</span>\
                         <button type=\"button\" class=\"nr-copy\">copy</button></div><pre class=\"chroma\"><code>",
                        escape(&lang)
                    );
                    for (c, p) in code::pieces(&lang, &src).unwrap_or_else(|| vec![(code::Class::Plain, &src)]) {
                        match code::letter(c) {
                            Some(l) => out += &format!("<span class=\"{l}\">{}</span>", escape(p)),
                            None => out += &escape(p),
                        }
                    }
                    out += "</code></pre></div>\n";
                }
                TagEnd::List(ordered) => out += if ordered { "</ol>\n" } else { "</ul>\n" },
                TagEnd::Item => out += "</li>\n",
                TagEnd::Table => out += "</tbody>\n</table>\n",
                TagEnd::TableHead => {
                    head = false;
                    out += "</tr>\n</thead>\n<tbody>\n";
                }
                TagEnd::TableRow => out += "</tr>\n",
                TagEnd::TableCell => out += if head { "</th>\n" } else { "</td>\n" },
                TagEnd::Emphasis => out += "</em>",
                TagEnd::Strong => out += "</strong>",
                TagEnd::Strikethrough => out += "</del>",
                TagEnd::Link => {
                    in_link -= 1;
                    if open.pop() == Some(true) {
                        out += "</a>";
                    }
                }
                TagEnd::Image => {
                    in_link -= 1;
                    out += "]</span>";
                }
                _ => {}
            },
            _ => {}
        }
    }
    out
}

const HEAD: Style = fg(USER).bold();
const CODE: Style = fg(WARN);
const URL: Style = Style { under: true, ..fg(LINK) };

/// s laid out for a terminal w cells wide.
pub fn rows(s: &str, w: usize) -> Vec<Row> {
    let (mut depth, mut deepest) = (0usize, 0);
    for e in events(s) {
        match e {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
        deepest = deepest.max(depth);
    }
    if deepest > DEEP {
        return wrap(&row(fg(FG), s.trim()), w);
    }
    let mut d = Doc { ev: events(s.trim()).peekable() };
    d.blocks(w.max(10), fg(FG), true)
}

struct Doc<'a, I: Iterator<Item = Event<'a>>> {
    ev: Peekable<I>,
}

fn is_inline(t: &Tag) -> bool {
    matches!(t, Tag::Emphasis | Tag::Strong | Tag::Strikethrough | Tag::Link { .. } | Tag::Image { .. })
}

impl<'a, I: Iterator<Item = Event<'a>>> Doc<'a, I> {
    /// The blocks up to the end of what holds them, that end included; apart
    /// puts an empty line between them.
    fn blocks(&mut self, w: usize, st: Style, apart: bool) -> Vec<Row> {
        let w = w.max(10);
        let mut out: Vec<Row> = vec![];
        loop {
            let b = match self.ev.peek() {
                None => return out,
                Some(Event::End(_)) => {
                    self.ev.next();
                    return out;
                }
                Some(Event::Rule) => {
                    self.ev.next();
                    vec![row(fg(DIM), "─".repeat(w))]
                }
                Some(Event::Start(t)) if !is_inline(t) => match self.ev.next() {
                    Some(Event::Start(t)) => self.block(t, w, st),
                    _ => vec![],
                },
                _ => {
                    let r = self.inline(st);
                    if r.is_empty() {
                        self.ev.next(); // nothing this knows
                    }
                    wrap(&r, w)
                }
            };
            if b.iter().all(|r| r.is_empty()) {
                continue;
            }
            if apart && !out.is_empty() {
                out.push(vec![]);
            }
            out.extend(b);
        }
    }

    fn block(&mut self, t: Tag<'a>, w: usize, st: Style) -> Vec<Row> {
        match t {
            Tag::Heading { level: l, .. } => {
                let mut r = row(HEAD, "#".repeat(level(l)) + " ");
                r.extend(self.inline(HEAD));
                self.ev.next();
                wrap(&r, w)
            }
            Tag::BlockQuote(_) => {
                let bar = (fg(DIM), "│ ");
                prefix(self.blocks(w - 2, fg(DIM), true), bar, bar)
            }
            Tag::CodeBlock(k) => {
                let src = self.words().replace('\t', "    ");
                let lang = match &k {
                    CodeBlockKind::Fenced(l) => l.split([' ', ',', '{']).next().unwrap_or(""),
                    CodeBlockKind::Indented => "",
                };
                let src = src.trim_end_matches('\n');
                let r: Row = match code::pieces(lang, src) {
                    Some(p) => p.into_iter().map(|(c, s)| (code::style(c), s.to_string())).collect(),
                    None => row(fg(FG), src),
                };
                prefix(wrap(&r, w - 2), (Style::default(), "  "), (Style::default(), "  "))
            }
            Tag::HtmlBlock => wrap(&row(st, self.words().trim_end_matches('\n')), w),
            Tag::List(start) => self.list(start, w, st),
            Tag::Table(a) => self.table(&a, w, st),
            // A paragraph, and whatever else holds text.
            _ => {
                let r = self.inline(st);
                if !matches!(self.ev.peek(), Some(Event::End(_)) | None) {
                    return self.blocks(w, st, true);
                }
                self.ev.next();
                wrap(&r, w)
            }
        }
    }

    fn list(&mut self, start: Option<u64>, w: usize, st: Style) -> Vec<Row> {
        let (mut out, mut n) = (vec![], start);
        while let Some(Event::Start(Tag::Item)) = self.ev.next() {
            let mark = n.map_or("• ".into(), |n| format!("{n}. "));
            n = n.map(|n| n + 1);
            // A paragraph in an item is a list with space between its items.
            let loose = matches!(self.ev.peek(), Some(Event::Start(Tag::Paragraph)));
            let mut b = self.blocks(w.saturating_sub(mark.len()), st, loose);
            if b.is_empty() {
                b.push(vec![]);
            }
            if loose && !out.is_empty() {
                out.push(vec![]);
            }
            let pad = " ".repeat(mark.chars().count());
            out.extend(prefix(b, (fg(DIM), &mark), (Style::default(), &pad)));
        }
        out
    }

    /// The text up to the end of what holds it, that end included.
    fn words(&mut self) -> String {
        let (mut out, mut depth) = (String::new(), 0);
        for e in self.ev.by_ref() {
            match e {
                Event::Start(_) => depth += 1,
                Event::End(_) if depth == 0 => break,
                Event::End(_) => depth -= 1,
                Event::Text(t) | Event::Code(t) | Event::Html(t) | Event::InlineHtml(t) => out += &t,
                Event::SoftBreak | Event::HardBreak => out.push(' '),
                _ => {}
            }
        }
        out
    }

    /// Text and what is in it, up to a block or an end, which stay.
    fn inline(&mut self, st: Style) -> Row {
        let mut out: Row = vec![];
        loop {
            match self.ev.peek() {
                Some(Event::Start(t)) if is_inline(t) => {}
                Some(Event::Text(_) | Event::Code(_) | Event::InlineHtml(_) | Event::Html(_)) => {}
                Some(Event::SoftBreak | Event::HardBreak | Event::TaskListMarker(_)) => {}
                _ => return out,
            }
            match self.ev.next() {
                Some(Event::Text(t)) => out.extend(links(&t).into_iter().map(|(is, p)| (if is { URL } else { st }, p.to_string()))),
                Some(Event::Code(t)) => out.push((Style { bold: st.bold, ..CODE }, t.to_string())),
                Some(Event::InlineHtml(t) | Event::Html(t)) => out.push((st, t.to_string())),
                Some(Event::SoftBreak) => out.push((st, " ".into())),
                Some(Event::HardBreak) => out.push((st, "\n".into())),
                Some(Event::TaskListMarker(on)) => {
                    out.push(if on { (fg(OK), "[✓] ".into()) } else { (fg(DIM), "[ ] ".into()) });
                }
                Some(Event::Start(t)) => {
                    let inner = match t {
                        Tag::Emphasis => Style { italic: true, ..st },
                        Tag::Strong => Style { bold: true, ..st },
                        Tag::Strikethrough => Style { strike: true, ..st },
                        Tag::Link { .. } => URL,
                        _ => fg(DIM),
                    };
                    let image = matches!(t, Tag::Image { .. });
                    if image {
                        out.push((inner, "[image: ".into()));
                    }
                    let r = self.inline(inner);
                    self.ev.next();
                    let said: String = r.iter().map(|(_, s)| s.as_str()).collect();
                    out.extend(r);
                    match t {
                        Tag::Link { dest_url, .. } if !dest_url.is_empty() && *dest_url != *said => {
                            out.push((fg(DIM), format!(" ({dest_url})")));
                        }
                        _ if image => out.push((inner, "]".into())),
                        _ => {}
                    }
                }
                _ => return out,
            }
        }
    }

    fn table(&mut self, aligns: &[Alignment], w: usize, st: Style) -> Vec<Row> {
        let mut table: Vec<Vec<Row>> = vec![];
        while let Some(Event::Start(t)) = self.ev.next() {
            let st = if t == Tag::TableHead { HEAD } else { st };
            let mut cells = vec![];
            while let Some(Event::Start(_)) = self.ev.next() {
                cells.push(self.inline(st));
                self.ev.next();
            }
            table.push(cells);
        }
        let n = aligns.len().max(1);
        let mut ws: Vec<usize> = (0..n).map(|i| table.iter().filter_map(|r| r.get(i)).map(width).max().unwrap_or(0).max(1)).collect();
        // Too wide: the widest columns give way.
        let room = w.saturating_sub(3 * n - 1).max(4 * n);
        while ws.iter().sum::<usize>() > room {
            if let Some(m) = ws.iter_mut().max() {
                *m -= 1;
            }
        }
        let line = |mid: &str| ws.iter().map(|w| "─".repeat(w + 2)).collect::<Vec<_>>().join(mid);
        let mut out = vec![];
        for (at, r) in table.iter().enumerate() {
            let cells: Vec<Vec<Row>> = (0..n).map(|i| wrap(r.get(i).unwrap_or(&vec![]), ws[i])).collect();
            for l in 0..cells.iter().map(Vec::len).max().unwrap_or(0) {
                let mut o: Row = vec![];
                for (i, c) in cells.iter().enumerate() {
                    let empty = vec![];
                    let c = c.get(l).unwrap_or(&empty);
                    let free = ws[i].saturating_sub(text::width(c));
                    let left = match aligns.get(i) {
                        Some(Alignment::Right) => free,
                        Some(Alignment::Center) => free / 2,
                        _ => 0,
                    };
                    if i > 0 {
                        o.push((fg(DIM), "│".into()));
                    }
                    o.push((st, " ".repeat(left + 1)));
                    o.extend(c.iter().cloned());
                    o.push((st, " ".repeat(free - left + 1)));
                }
                out.push(o);
            }
            if at == 0 {
                out.push(row(fg(DIM), line("┼")));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_cannot_run_anything_in_the_page() {
        let h = html("<script>alert(1)</script>\n\nhi <img src=x onerror=alert(1)> [x](javascript:alert(1)) ![pic](https://evil.example/?q=1)\n\n```html\n<b onclick=x>\n```\n\n```\n<i>\n```\n\n[a](https://x\"onclick=y) <javascript:z>\n\n```\"><script>\nx\n```");
        for bad in ["<script", "<img", "href=\"javascript:", "evil.example", "<b ", "<i>", "\"onclick"] {
            assert!(!h.contains(bad), "{bad} got through:\n{h}");
        }
    }

    #[test]
    fn html_of_the_usual_things() {
        let h = html("| a | b |\n|--:|---|\n| 1 | 2 |\n\n```go\nfunc main() {}\n```\n\n3. x\n4. [ ] y\n\nsee https://a.example/b_c_d. **ok**");
        for want in ["<th align=\"right\">a</th>", "<td>2</td>", "<span class=\"k\">func</span>", "<ol start=\"3\">", "type=\"checkbox\"",
            "<a href=\"https://a.example/b_c_d\">https://a.example/b_c_d</a>. <strong>ok</strong>", "<tbody>"] {
            assert!(h.contains(want), "{want} not in {h}");
        }
        assert!(!h.contains("style="));
    }

    fn show(s: &str, w: usize) -> Vec<String> {
        text::plain(&rows(s, w)).iter().map(|r| r.trim_end().to_string()).collect()
    }

    #[test]
    fn terminal_layout() {
        assert_eq!(show("# Hi *you*\n\none two three\nfour", 14), ["# Hi you", "", "one two three", "four"]);
        assert_eq!(show("- a\n- b\n  - c\n\n1. x\n\n2. y", 20), ["• a", "• b", "  • c", "", "1. x", "", "2. y"]);
        assert_eq!(show("> quoted text here", 14), ["│ quoted text", "│ here"]);
        assert_eq!(show("```py\nif x:\n\treturn 1\n```", 40), ["  if x:", "      return 1"]);
        assert_eq!(show("[docs](http://d) and http://e, ok", 60), ["docs (http://d) and http://e, ok"]);
        assert_eq!(show("- [x] done\n- [ ] not", 30), ["• [✓] done", "• [ ] not"]);
        assert_eq!(show("a  \nb <b>c</b>\n\n---", 12), ["a", "b <b>c</b>", "", "────────────"]);
        assert_eq!(show("| n | what |\n|--:|---|\n| 1 | a |\n| 10 | long words wrap |", 20),
            ["  n │ what", "────┼───────────────", "  1 │ a", " 10 │ long words", "    │ wrap"]);
        assert_eq!(show("a\x1b[31mb", 20), ["a[31mb"]);
        assert!(show("", 20).is_empty());
    }

    #[test]
    fn cut_off_and_deep_text_is_shown_too() {
        let all = "# a\n\n- b **c** `d\n\n  ```rs\n  let x = 1;\n  ```\n> - q\n\n| a | b |\n|---|---|\n| [l](u) | ![i](j) |\n\n<div>\né</div> ~~s~~";
        for (i, _) in all.char_indices() {
            rows(&all[..i], 12);
            html(&all[..i]);
        }
        assert!(!rows(&">".repeat(5000), 20).is_empty());
        html(&">".repeat(5000));
        rows(&"- ".repeat(5000), 20);
        rows(&"*a ".repeat(5000), 20);
        rows(&"[".repeat(5000), 20);
    }
}
