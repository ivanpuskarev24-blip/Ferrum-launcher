//! Разбор описаний проектов (Markdown у Modrinth, HTML у CurseForge) в простые блоки для показа внутри лаунчера.
use pulldown_cmark::{Event, Parser, Tag, TagEnd};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Heading(u8, Vec<Span>),
    Para(Vec<Span>),
    /// Пункт списка (глубина вложенности с нуля).
    Item(usize, Vec<Span>),
    Quote(Vec<Span>),
    Code(String),
    /// Картинка из описания (только http/https).
    Image(String),
    Rule,
}

const MAX_BLOCKS: usize = 600;
const MAX_INPUT: usize = 300_000;
const MAX_IMAGES: usize = 12;

#[derive(Clone, Copy, PartialEq)]
enum Cur {
    Para,
    Heading(u8),
    Item(usize),
    Quote,
}

struct Builder {
    blocks: Vec<Block>,
    spans: Vec<Span>,
    cur: Cur,
    bold: u32,
    italic: u32,
    code: u32,
    skip: u32,
    links: Vec<String>,
    depth: usize,
    in_code: Option<String>,
    images: usize,
}

/// Значение атрибута тега (`href`, `src`…), в кавычках или без.
fn attr(tag: &str, name: &str) -> Option<String> {
    let key = format!("{name}=");
    let i = tag.find(&key)?;
    let v = &tag[i + key.len()..];
    let q = v.chars().next()?;
    let raw = if q == '"' || q == '\'' { v[1..].split(q).next()? } else { v.split(char::is_whitespace).next()? };
    Some(decode_entities(raw))
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(end) = tail.find(';').filter(|e| *e <= 10) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let ent = &tail[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => ent
                .strip_prefix('#')
                .and_then(|n| match n.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16).ok(),
                    None => n.parse().ok(),
                })
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Схлопывает пробелы и переводы строк в один пробел.
fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !prev_space {
                out.push(' ');
            }
            prev_space = true;
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    out
}

impl Builder {
    fn new() -> Builder {
        Builder { blocks: vec![], spans: vec![], cur: Cur::Para, bold: 0, italic: 0, code: 0, skip: 0, links: vec![], depth: 0, in_code: None, images: 0 }
    }

    fn text(&mut self, t: &str) {
        if t.is_empty() || self.skip > 0 {
            return;
        }
        if let Some(c) = self.in_code.as_mut() {
            c.push_str(t);
            return;
        }
        self.spans.push(Span {
            text: t.to_string(),
            bold: self.bold > 0 || matches!(self.cur, Cur::Heading(_)),
            italic: self.italic > 0,
            code: self.code > 0,
            link: self.links.last().filter(|l| !l.is_empty()).cloned(),
        });
    }

    fn flush(&mut self) {
        let mut spans = std::mem::take(&mut self.spans);
        if let Some(f) = spans.first_mut() {
            f.text = f.text.trim_start().to_string();
        }
        if let Some(l) = spans.last_mut() {
            l.text = l.text.trim_end().to_string();
        }
        spans.retain(|s| !s.text.is_empty());
        if spans.is_empty() {
            return;
        }
        self.blocks.push(match self.cur {
            Cur::Para => Block::Para(spans),
            Cur::Heading(n) => Block::Heading(n, spans),
            Cur::Item(d) => Block::Item(d, spans),
            Cur::Quote => Block::Quote(spans),
        });
    }

    fn start(&mut self, c: Cur) {
        self.flush();
        self.cur = c;
    }

    fn end(&mut self) {
        self.flush();
        self.cur = Cur::Para;
    }

    /// Картинка отдельным блоком; значки-бейджи и svg пропускаются (их нечем показать).
    fn image(&mut self, url: &str) {
        let u = url.trim();
        let low = u.to_ascii_lowercase();
        let skip = !(low.starts_with("http://") || low.starts_with("https://"))
            || low.split(['?', '#']).next().unwrap_or("").ends_with(".svg")
            || low.contains("shields.io")
            || low.contains("badge");
        if self.skip > 0 || self.in_code.is_some() || skip || self.images >= MAX_IMAGES {
            return;
        }
        self.flush();
        self.images += 1;
        self.blocks.push(Block::Image(u.to_string()));
    }

    fn line_break(&mut self) {
        if self.cur == Cur::Para {
            self.flush();
        } else {
            self.text(" ");
        }
    }

    fn tag(&mut self, raw: &str) {
        let t = raw.trim();
        let closing = t.starts_with('/');
        let t = t.trim_start_matches('/').trim_end_matches('/').trim();
        let name = t.split(char::is_whitespace).next().unwrap_or("").to_ascii_lowercase();
        let delta = |v: &mut u32| {
            if closing {
                *v = v.saturating_sub(1)
            } else {
                *v += 1
            }
        };
        match name.as_str() {
            "br" => self.line_break(),
            "p" | "div" | "center" | "section" | "table" | "tr" | "td" | "th" | "details" | "summary" | "figure" => self.flush(),
            "img" => {
                if let Some(src) = attr(t, "src") {
                    self.image(&src);
                }
            }
            "hr" => {
                self.end();
                self.blocks.push(Block::Rule);
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                if closing {
                    self.end()
                } else {
                    self.start(Cur::Heading(name.as_bytes()[1] - b'0'))
                }
            }
            "ul" | "ol" => {
                self.flush();
                if closing {
                    self.depth = self.depth.saturating_sub(1)
                } else {
                    self.depth += 1
                }
            }
            "li" => {
                if closing {
                    self.end()
                } else {
                    self.start(Cur::Item(self.depth.saturating_sub(1)))
                }
            }
            "blockquote" => {
                if closing {
                    self.end()
                } else {
                    self.start(Cur::Quote)
                }
            }
            "pre" => {
                if closing {
                    if let Some(c) = self.in_code.take() {
                        let c = c.trim_matches('\n').to_string();
                        if !c.trim().is_empty() {
                            self.blocks.push(Block::Code(c));
                        }
                    }
                } else {
                    self.flush();
                    self.in_code = Some(String::new());
                }
            }
            "b" | "strong" => delta(&mut self.bold),
            "i" | "em" => delta(&mut self.italic),
            "code" => delta(&mut self.code),
            "script" | "style" => delta(&mut self.skip),
            "a" => {
                if closing {
                    self.links.pop();
                } else {
                    self.links.push(attr(t, "href").unwrap_or_default());
                }
            }
            _ => {}
        }
    }

    fn html(&mut self, s: &str) {
        let mut rest = s;
        while let Some(i) = rest.find('<') {
            self.text_html(&rest[..i]);
            let after = &rest[i + 1..];
            if let Some(c) = after.strip_prefix("!--") {
                rest = c.find("-->").map(|j| &c[j + 3..]).unwrap_or("");
                continue;
            }
            match after.find('>') {
                Some(j) => {
                    self.tag(&after[..j]);
                    rest = &after[j + 1..];
                }
                None => return,
            }
        }
        self.text_html(rest);
    }

    fn text_html(&mut self, t: &str) {
        let d = decode_entities(t);
        if self.in_code.is_some() {
            self.text(&d);
        } else {
            self.text(&collapse(&d));
        }
    }

    fn finish(mut self) -> Vec<Block> {
        if let Some(c) = self.in_code.take() {
            if !c.trim().is_empty() {
                self.blocks.push(Block::Code(c));
            }
        }
        self.flush();
        self.blocks.truncate(MAX_BLOCKS);
        self.blocks
    }
}

fn clip(s: &str) -> &str {
    if s.len() <= MAX_INPUT {
        return s;
    }
    let mut n = MAX_INPUT;
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

pub fn from_html(s: &str) -> Vec<Block> {
    let mut b = Builder::new();
    b.html(clip(s));
    b.finish()
}

pub fn from_markdown(s: &str) -> Vec<Block> {
    let mut b = Builder::new();
    for ev in Parser::new(clip(s)) {
        match ev {
            Event::Start(t) => match t {
                Tag::Heading { level, .. } => b.start(Cur::Heading(level as u8)),
                Tag::Paragraph => b.flush(),
                Tag::BlockQuote(_) => b.start(Cur::Quote),
                Tag::List(_) => {
                    b.flush();
                    b.depth += 1;
                }
                Tag::Item => b.start(Cur::Item(b.depth.saturating_sub(1))),
                Tag::CodeBlock(_) => {
                    b.flush();
                    b.in_code = Some(String::new());
                }
                Tag::Emphasis => b.italic += 1,
                Tag::Strong => b.bold += 1,
                Tag::Link { dest_url, .. } => b.links.push(dest_url.to_string()),
                Tag::Image { dest_url, .. } => {
                    b.image(&dest_url);
                    b.skip += 1;
                }
                _ => {}
            },
            Event::End(t) => match t {
                TagEnd::Heading(_) | TagEnd::BlockQuote(_) | TagEnd::Item => b.end(),
                TagEnd::Paragraph => b.flush(),
                TagEnd::List(_) => {
                    b.flush();
                    b.depth = b.depth.saturating_sub(1);
                }
                TagEnd::CodeBlock => {
                    if let Some(c) = b.in_code.take() {
                        let c = c.trim_matches('\n').to_string();
                        if !c.trim().is_empty() {
                            b.blocks.push(Block::Code(c));
                        }
                    }
                }
                TagEnd::Emphasis => b.italic = b.italic.saturating_sub(1),
                TagEnd::Strong => b.bold = b.bold.saturating_sub(1),
                TagEnd::Link => {
                    b.links.pop();
                }
                TagEnd::Image => b.skip = b.skip.saturating_sub(1),
                _ => {}
            },
            Event::Text(t) => b.text(&t),
            Event::Code(t) => {
                b.code += 1;
                b.text(&t);
                b.code -= 1;
            }
            Event::SoftBreak => b.text(" "),
            Event::HardBreak => b.line_break(),
            Event::Rule => {
                b.end();
                b.blocks.push(Block::Rule);
            }
            Event::Html(h) | Event::InlineHtml(h) => b.html(&h),
            _ => {}
        }
    }
    b.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(spans: &[Span]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn markdown_basic() {
        let b = from_markdown("# Title\n\nHello **bold** [site](http://a.b) ![img](x.png)\n\n- one\n- two\n\n```\ncode\n```\n");
        assert!(matches!(&b[0], Block::Heading(1, s) if plain(s) == "Title"));
        let Block::Para(p) = &b[1] else { panic!("{b:?}") };
        assert_eq!(plain(p), "Hello bold site");
        assert!(p[1].bold && p[3].link.as_deref() == Some("http://a.b"));
        assert!(matches!(&b[2], Block::Item(0, s) if plain(s) == "one"));
        assert!(matches!(&b[3], Block::Item(0, s) if plain(s) == "two"));
        assert_eq!(b[4], Block::Code("code".into()));
    }

    #[test]
    fn html_basic() {
        let b = from_html("<h2>Hi</h2><p>A&amp;B <b>x</b><br>next &#1087;</p><ul><li>one</li><li><p>two</p></li></ul><script>bad()</script><!-- c --><hr>");
        assert!(matches!(&b[0], Block::Heading(2, s) if plain(s) == "Hi"));
        assert!(matches!(&b[1], Block::Para(s) if plain(s) == "A&B x"));
        assert!(matches!(&b[2], Block::Para(s) if plain(s) == "next п"));
        assert!(matches!(&b[3], Block::Item(0, s) if plain(s) == "one"));
        assert!(matches!(&b[4], Block::Item(0, s) if plain(s) == "two"));
        assert_eq!(b[5], Block::Rule);
        assert_eq!(b.len(), 6);
    }

    #[test]
    fn images_are_blocks() {
        let md = from_markdown("Text ![a](https://x.y/a.png) more ![b](rel.png) ![c](https://img.shields.io/x.svg)");
        assert_eq!(md.iter().filter(|b| matches!(b, Block::Image(u) if u == "https://x.y/a.png")).count(), 1);
        assert_eq!(md.iter().filter(|b| matches!(b, Block::Image(_))).count(), 1);
        let h = from_html("<p>Hi <img src=\"https://x.y/b.jpg\" width=\"5\"> there</p><img src='https://x.y/c.svg'>");
        assert_eq!(h.iter().filter(|b| matches!(b, Block::Image(u) if u == "https://x.y/b.jpg")).count(), 1);
        assert_eq!(h.iter().filter(|b| matches!(b, Block::Image(_))).count(), 1);
    }

    #[test]
    fn broken_input_does_not_panic() {
        let _ = from_html("<a href=\"x");
        let _ = from_html("a & b &#99999999; <unclosed");
        let _ = from_markdown("<div><p>ok");
    }
}
