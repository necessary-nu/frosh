//! Finds the tags and comments in rendered HTML where a browser would, for the
//! passes that edit a page after it is rendered. It reads any input in one
//! forward walk and never fails; it does not check, repair or sanitise.

use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token<'a> {
    Doctype { end: usize },
    Comment { text: &'a str, span: Range<usize> },
    Open(Tag<'a>),
    Close(Tag<'a>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tag<'a> {
    html: &'a str,
    pub name: &'a str,
    pub start: usize,
    pub end: usize,
    pub attrs_start: usize,
    /// Where another attribute can be written, with a space before it.
    pub attrs_end: usize,
    /// Whether the element ends with its start tag, so that no end tag follows.
    pub is_empty: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attr<'a> {
    pub name: &'a str,
    /// The value as written, with its character references.
    pub value: &'a str,
    pub value_start: usize,
    pub is_quoted: bool,
    end: usize,
}

impl<'a> Tag<'a> {
    pub fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }

    pub fn attrs(&self) -> impl Iterator<Item = Attr<'a>> + use<'a> {
        let html = self.html;
        let mut pos = self.attrs_start;
        std::iter::from_fn(move || match next_attr(html, pos)? {
            TagPart::Attr(attr) => {
                pos = attr.end;
                Some(attr)
            }
            TagPart::End { .. } => None,
        })
    }

    /// The first attribute called `name`, which is the one a browser keeps.
    pub fn attr(&self, name: &str) -> Option<Attr<'a>> {
        self.attrs()
            .find(|attr| attr.name.eq_ignore_ascii_case(name))
    }

    fn read(html: &'a str, start: usize, name_start: usize) -> Option<Self> {
        let bytes = html.as_bytes();
        let mut attrs_start = name_start;
        while !matches!(*bytes.get(attrs_start)?, b'/' | b'>') && !is_space(bytes[attrs_start]) {
            attrs_start += 1;
        }
        let mut pos = attrs_start;
        let mut attrs_end = attrs_start;
        loop {
            match next_attr(html, pos)? {
                TagPart::Attr(attr) => {
                    pos = attr.end;
                    // After a bare `=` a new attribute would be read as the value.
                    if bytes[pos - 1] != b'=' {
                        attrs_end = pos;
                    }
                }
                TagPart::End { end, self_closing } => {
                    return Some(Self {
                        html,
                        name: &html[name_start..attrs_start],
                        start,
                        end,
                        attrs_start,
                        attrs_end,
                        is_empty: self_closing,
                    });
                }
            }
        }
    }
}

enum TagPart<'a> {
    Attr(Attr<'a>),
    End { end: usize, self_closing: bool },
}

/// Reads one attribute, or the end of the tag. `None` means the input stops
/// inside the tag, which a browser then drops.
fn next_attr(html: &str, mut pos: usize) -> Option<TagPart<'_>> {
    let bytes = html.as_bytes();
    let mut self_closing = false;
    loop {
        match *bytes.get(pos)? {
            b'>' => {
                let end = pos + 1;
                return Some(TagPart::End { end, self_closing });
            }
            b'/' => self_closing = true,
            byte if is_space(byte) => self_closing = false,
            _ => break,
        }
        pos += 1;
    }

    let name_start = pos;
    // A name may start with `=`, so the first byte is not tested.
    pos += 1;
    while !matches!(*bytes.get(pos)?, b'/' | b'>' | b'=') && !is_space(bytes[pos]) {
        pos += 1;
    }
    let mut attr = Attr {
        name: &html[name_start..pos],
        value: "",
        value_start: pos,
        is_quoted: false,
        end: pos,
    };

    pos = skip_space(bytes, pos);
    if *bytes.get(pos)? != b'=' {
        return Some(TagPart::Attr(attr));
    }
    attr.end = pos + 1;
    pos = skip_space(bytes, pos + 1);
    match *bytes.get(pos)? {
        quote @ (b'"' | b'\'') => {
            attr.value_start = pos + 1;
            let len = html[attr.value_start..].find(char::from(quote))?;
            attr.value = &html[attr.value_start..attr.value_start + len];
            attr.is_quoted = true;
            attr.end = attr.value_start + len + 1;
        }
        b'>' => {}
        _ => {
            attr.value_start = pos;
            while *bytes.get(pos)? != b'>' && !is_space(bytes[pos]) {
                pos += 1;
            }
            attr.value = &html[attr.value_start..pos];
            attr.end = pos;
        }
    }
    Some(TagPart::Attr(attr))
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

fn skip_space(bytes: &[u8], mut pos: usize) -> usize {
    while bytes.get(pos).copied().is_some_and(is_space) {
        pos += 1;
    }
    pos
}

/// Walks the tags and comments of `html` in order. Everything else, including
/// markup that the input cuts short, is text and is passed over.
// [spec:frosh:req:ssr.html-scanning]
#[derive(Clone, Debug)]
pub struct Tokens<'a> {
    html: &'a str,
    pos: usize,
    /// The element whose raw text `pos` is at the start of, if any.
    raw_text: Option<&'a str>,
    /// The open `<svg>` and `<math>` elements, whose content has empty tags
    /// and no raw text, and the SVG elements whose content is HTML again.
    foreign: Vec<&'a str>,
}

impl<'a> Tokens<'a> {
    pub fn new(html: &'a str) -> Self {
        Self {
            html,
            pos: 0,
            raw_text: None,
            foreign: Vec::new(),
        }
    }

    /// Moves past the element that `open`, the tag just read, starts, and
    /// gives its end tag. When it has none, the rest of the input is inside it.
    pub fn close_of(&mut self, open: Tag<'a>) -> Option<Tag<'a>> {
        let mut depth = 0usize;
        self.find_map(|token| {
            match token {
                Token::Open(tag) if tag.is(open.name) && !tag.is_empty => depth += 1,
                Token::Close(tag) if tag.is(open.name) => {
                    if depth == 0 {
                        return Some(tag);
                    }
                    depth -= 1;
                }
                _ => {}
            }
            None
        })
    }

    /// Moves past the end tag of `open`, the tag just read, if nothing at all
    /// stands between the two, and gives the range of both.
    pub fn take_if_childless(&mut self, open: Tag<'a>) -> Option<Range<usize>> {
        let mut ahead = self.clone();
        match ahead.next() {
            Some(Token::Close(close)) if close.start == open.end && close.is(open.name) => {
                *self = ahead;
                Some(open.start..close.end)
            }
            _ => None,
        }
    }

    fn skip_past(&mut self, needle: &str) -> Option<()> {
        self.pos += self.html[self.pos..].find(needle)? + needle.len();
        Some(())
    }

    /// The `<svg>` or `<math>` whose own content is being read.
    fn foreign_root(&self) -> Option<&'a str> {
        let innermost = *self.foreign.last()?;
        starts_foreign_content(innermost).then_some(innermost)
    }

    fn enter(&mut self, tag: &mut Tag<'a>) {
        let mut buf = [0; LONGEST_NAME];
        let name = lowercase(tag.name, &mut buf);
        if leaves_foreign_content(name) {
            while self.foreign_root().is_some() {
                self.foreign.pop();
            }
        }
        let root = self.foreign_root();
        let is_tracked = match root {
            Some(root) => {
                let holds_html = matches!(name, b"foreignobject" | b"desc" | b"title");
                tag.is(root) || (holds_html && root.eq_ignore_ascii_case("svg"))
            }
            None => starts_foreign_content(tag.name),
        };
        if is_tracked && !tag.is_empty {
            self.foreign.push(tag.name);
        }
        if root.is_none() && !is_tracked {
            // HTML ignores the slash of `<div/>`.
            tag.is_empty = is_void(name);
            if is_raw_text(name) {
                self.raw_text = Some(tag.name);
            }
        }
    }

    fn read(&mut self) -> Option<Token<'a>> {
        if let Some(name) = self.raw_text.take() {
            self.pos = raw_text_end(self.html, self.pos, name)?;
        }
        let bytes = self.html.as_bytes();
        loop {
            self.pos += self.html[self.pos..].find('<')?;
            let start = self.pos;
            let rest = &self.html[start..];
            match *bytes.get(start + 1)? {
                b'a'..=b'z' | b'A'..=b'Z' => {
                    let mut tag = Tag::read(self.html, start, start + 1)?;
                    self.pos = tag.end;
                    self.enter(&mut tag);
                    return Some(Token::Open(tag));
                }
                b'/' if bytes.get(start + 2)?.is_ascii_alphabetic() => {
                    let tag = Tag::read(self.html, start, start + 2)?;
                    self.pos = tag.end;
                    if self.foreign.last().is_some_and(|open| tag.is(open)) {
                        self.foreign.pop();
                    }
                    return Some(Token::Close(tag));
                }
                b'!' if rest.starts_with("<!--") => {
                    let (text_end, end) = comment_end(self.html, start + 4)?;
                    self.pos = end;
                    return Some(Token::Comment {
                        text: &self.html[start + 4..text_end],
                        span: start..end,
                    });
                }
                b'!' if rest.starts_with("<![CDATA[") && !self.foreign.is_empty() => {
                    self.skip_past("]]>")?;
                }
                b'!' if bytes[start + 2..]
                    .get(..7)
                    .is_some_and(|word| word.eq_ignore_ascii_case(b"doctype")) =>
                {
                    self.skip_past(">")?;
                    return Some(Token::Doctype { end: self.pos });
                }
                b'/' | b'!' | b'?' => self.skip_past(">")?,
                _ => self.pos = start + 1,
            }
        }
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let token = self.read();
        if token.is_none() {
            self.pos = self.html.len();
        }
        token
    }
}

/// The end of a comment's text and of the comment, for one whose text starts
/// at `pos`. `<!-->` and `<!--->` are whole comments.
fn comment_end(html: &str, pos: usize) -> Option<(usize, usize)> {
    for abrupt in [">", "->"] {
        if html[pos..].starts_with(abrupt) {
            return Some((pos, pos + abrupt.len()));
        }
    }
    let bytes = html.as_bytes();
    let mut from = pos;
    loop {
        let dashes = from + html[from..].find("--")?;
        match bytes.get(dashes + 2)? {
            b'>' => return Some((dashes, dashes + 3)),
            b'!' if bytes.get(dashes + 3) == Some(&b'>') => return Some((dashes, dashes + 4)),
            _ => from = dashes + 1,
        }
    }
}

fn raw_text_end(html: &str, mut pos: usize, name: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let is_tag = |pos: usize, open: &str| {
        let name_end = pos + open.len() + name.len();
        html[pos..].starts_with(open)
            && bytes
                .get(pos + open.len()..name_end)
                .is_some_and(|found| found.eq_ignore_ascii_case(name.as_bytes()))
            && bytes
                .get(name_end)
                .is_some_and(|&byte| is_space(byte) || matches!(byte, b'/' | b'>'))
    };
    if !name.eq_ignore_ascii_case("script") {
        loop {
            pos += html[pos..].find("</")?;
            if is_tag(pos, "</") {
                return Some(pos);
            }
            pos += 2;
        }
    }
    // Inside `<!-- -->` a script's text may hold a whole `<script>` element.
    let mut in_comment = false;
    let mut in_inner_script = false;
    loop {
        match *bytes.get(pos)? {
            b'<' if is_tag(pos, "</") => {
                if !in_inner_script {
                    return Some(pos);
                }
                in_inner_script = false;
            }
            b'<' if in_comment && is_tag(pos, "<") => in_inner_script = true,
            b'<' if !in_comment && html[pos..].starts_with("<!--") => {
                in_comment = true;
                // The comment's own dashes can be part of its `-->`.
                pos += 1;
            }
            b'-' if in_comment && html[pos..].starts_with("-->") => {
                in_comment = false;
                in_inner_script = false;
            }
            _ => {}
        }
        pos += 1;
    }
}

const LONGEST_NAME: usize = "foreignobject".len();

/// Longer names mean nothing to the scanner and come back empty.
fn lowercase<'b>(name: &str, buf: &'b mut [u8; LONGEST_NAME]) -> &'b [u8] {
    let Some(lower) = buf.get_mut(..name.len()) else {
        return &[];
    };
    lower.copy_from_slice(name.as_bytes());
    lower.make_ascii_lowercase();
    lower
}

const fn is_void(name: &[u8]) -> bool {
    matches!(
        name,
        b"area"
            | b"base"
            | b"basefont"
            | b"bgsound"
            | b"br"
            | b"col"
            | b"embed"
            | b"frame"
            | b"hr"
            | b"img"
            | b"input"
            | b"keygen"
            | b"link"
            | b"meta"
            | b"param"
            | b"source"
            | b"track"
            | b"wbr"
    )
}

/// `<noscript>` is raw text only while scripts run. It is read as markup,
/// because its content has to work when they do not.
const fn is_raw_text(name: &[u8]) -> bool {
    matches!(
        name,
        b"iframe"
            | b"noembed"
            | b"noframes"
            | b"script"
            | b"style"
            | b"textarea"
            | b"title"
            | b"xmp"
    )
}

/// Whether an island can be wrapped in `name`: a lowercase name that ends where
/// a browser ends it, of an element that holds markup. `<object>` is left out
/// because it hides its content when it loads.
// [spec:frosh:req:islands.wrapper-names]
pub const fn is_wrapper_name(name: &str) -> bool {
    let name = name.as_bytes();
    let Some(b'a'..=b'z') = name.first() else {
        return false;
    };
    let mut at = 1;
    while at < name.len() {
        if !matches!(name[at], b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | 0x80..) {
            return false;
        }
        at += 1;
    }
    let holds_markup = !is_void(name) && !is_raw_text(name);
    holds_markup
        && !matches!(
            name,
            b"math" | b"noscript" | b"object" | b"plaintext" | b"svg" | b"template"
        )
}

fn starts_foreign_content(name: &str) -> bool {
    name.eq_ignore_ascii_case("svg") || name.eq_ignore_ascii_case("math")
}

/// The HTML start tags that close an open `<svg>` or `<math>`.
fn leaves_foreign_content(name: &[u8]) -> bool {
    matches!(
        name,
        b"b" | b"big"
            | b"blockquote"
            | b"body"
            | b"br"
            | b"center"
            | b"code"
            | b"dd"
            | b"div"
            | b"dl"
            | b"dt"
            | b"em"
            | b"embed"
            | b"h1"
            | b"h2"
            | b"h3"
            | b"h4"
            | b"h5"
            | b"h6"
            | b"head"
            | b"hr"
            | b"i"
            | b"img"
            | b"li"
            | b"listing"
            | b"menu"
            | b"meta"
            | b"nobr"
            | b"ol"
            | b"p"
            | b"pre"
            | b"ruby"
            | b"s"
            | b"small"
            | b"span"
            | b"strike"
            | b"strong"
            | b"sub"
            | b"sup"
            | b"table"
            | b"tt"
            | b"u"
            | b"ul"
            | b"var"
    )
}

/// Builds an edited copy of `html`, allocating only once there is an edit.
pub struct Edits<'a> {
    html: &'a str,
    out: String,
    copied: usize,
}

impl<'a> Edits<'a> {
    pub fn new(html: &'a str) -> Self {
        Self {
            html,
            out: String::new(),
            copied: 0,
        }
    }

    /// Leaves out `range`, and gives the buffer to write its replacement to.
    /// Ranges must be given in order.
    pub fn replace(&mut self, range: Range<usize>) -> &mut String {
        if self.copied == 0 {
            self.out.reserve(self.html.len() + 64);
        }
        self.out.push_str(&self.html[self.copied..range.start]);
        self.copied = range.end;
        &mut self.out
    }

    /// `None` when there was no edit.
    pub fn finish(mut self) -> Option<String> {
        if self.copied == 0 && self.out.is_empty() {
            return None;
        }
        self.out.push_str(&self.html[self.copied..]);
        Some(self.out)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShellEnds {
    pub head: Option<usize>,
    pub body: Option<usize>,
}

pub fn shell_ends(html: &str) -> ShellEnds {
    let mut ends = ShellEnds::default();
    for token in Tokens::new(html) {
        if let Token::Close(tag) = token {
            if tag.is("body") {
                ends.body = Some(tag.start);
            } else if ends.head.is_none() && tag.is("head") {
                ends.head = Some(tag.start);
            }
        }
    }
    ends
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::{Token, Tokens, is_wrapper_name, shell_ends};

    /// Writes the tokens back in one plain form, with `/>` for empty elements.
    fn trace(html: &str) -> String {
        let mut out = String::new();
        for token in Tokens::new(html) {
            match token {
                Token::Doctype { end } => out.push_str(&format!("!{end}")),
                Token::Comment { text, span } => {
                    assert!(html[span].contains(text));
                    out.push_str(&format!("<!--{text}-->"));
                }
                Token::Open(tag) => {
                    assert!(html[tag.start..tag.end].starts_with('<'));
                    out.push_str(&format!("<{}", tag.name));
                    for attr in tag.attrs() {
                        assert!(html[attr.value_start..].starts_with(attr.value));
                        out.push_str(&format!(" {}={}", attr.name, attr.value));
                    }
                    out.push_str(if tag.is_empty { "/>" } else { ">" });
                }
                Token::Close(tag) => out.push_str(&format!("</{}>", tag.name)),
            }
        }
        out
    }

    // [spec:frosh:req:ssr.html-scanning/test]
    #[test]
    fn tokens_are_where_a_browser_finds_them() -> Result<(), String> {
        struct Report {
            traces: Vec<(&'static str, String, &'static str)>,
        }

        fn produce() -> Report {
            let traces = [
                ("a < b <3 <<b>x</b>", "<b></b>"),
                ("<!DOCTYPE html><P>x</P >", "!15<P></P>"),
                (
                    "<a href=\"a>b\"title='\"' x = 1/ disabled =y/>z",
                    "<a href=a>b title=\" x=1/ disabled=y/>",
                ),
                ("<a =b c= >", "<a =b= c=>"),
                ("<br/><div/><img><Col >", "<br/><div><img/><Col/>"),
                (
                    "<!--a--b--><!--><!---><b><!--c--!><!-- <i> -->",
                    "<!--a--b--><!----><!----><b><!--c--><!-- <i> -->",
                ),
                ("<?php <b> ?></ x><b></><!x y><i>", "<b><i>"),
                (
                    "<Title a=1><b>'</titlex></TITLE\n><i>",
                    "<Title a=1></TITLE><i>",
                ),
                ("<style>/*<!--*/</style><b>", "<style></style><b>"),
                (
                    "<script><!--<script></script><b>--></script><i>",
                    "<script></script><i>",
                ),
                (
                    "<script><!--><script></script><b>",
                    "<script></script><b>",
                ),
                ("<noscript><img></noscript>", "<noscript><img/></noscript>"),
                (
                    "<svg><title/><style/><path/><title><b></title></svg><title/><b>",
                    "<svg><title/><style/><path/><title><b></title></svg><title>",
                ),
                (
                    "<svg><![CDATA[<b>]]><foreignObject><style><b></style><div/></foreignObject><g/></svg>",
                    "<svg><foreignObject><style></style><div></foreignObject><g/></svg>",
                ),
                ("<math><mi/><p><style/><b>", "<math><mi/><p><style>"),
                ("<svg/><g/><![CDATA[<b>]]>", "<svg/><g>"),
                ("<b><a href=\"x", "<b>"),
                ("<b><a href=x", "<b>"),
                ("<b></b", "<b>"),
                ("<b><!-- <i> --", "<b>"),
                ("<b><textarea><i></textarea", "<b><textarea>"),
            ]
            .map(|(html, expected)| (html, trace(html), expected))
            .to_vec();
            Report { traces }
        }

        fn assert_report(Report { traces }: Report) -> Result<(), String> {
            for (html, found, expected) in traces {
                if found != expected {
                    return Err(format!("{html}\nexpected {expected}\n     got {found}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn mangled_html_survives_every_pass_in_linear_time() -> Result<(), String> {
        struct Report {
            passes: usize,
            seconds: u64,
        }

        fn run_passes(html: &str) -> usize {
            trace(html);
            shell_ends(html);
            crate::inject_head_into_document(html.to_owned());
            crate::extract_head_templates(html);
            crate::unwrap_document_element(html.to_owned());
            let marked = crate::materialize_partial_markers(html);
            let _ = crate::parse_partial_regions(&marked);
            1
        }

        fn produce() -> Report {
            const PAGE: &str = concat!(
                "<!doctype html><frosh-html lang='sé'><head><title>Ünï <b></title>",
                "<meta name=description content=🎉></head><body data-x=\"a>b\">",
                "<template data-frosh-head=\"true\"><title>Nÿ</title><template>é</template></template>",
                "<template data-frosh-partial-open=\"ø:replace\"></template><p é=ü>ß</p>",
                "<template data-frosh-partial-close=\"1\"></template><!-- 🦀 --!>",
                "<svg><title>💥</title><![CDATA[ ü ]]></svg>",
                "<script><!--<script>é</script>--></script></body></frosh-html>",
            );
            let started = std::time::Instant::now();
            let mut passes = 0;
            for (at, c) in PAGE.char_indices() {
                let rest = &PAGE[at + c.len_utf8()..];
                passes += run_passes(&PAGE[..at]);
                passes += run_passes(&PAGE[at..]);
                passes += run_passes(&format!("{}{rest}", &PAGE[..at]));
                for noise in ["<", ">", "\"", "'", "=", "/", "-", "é"] {
                    passes += run_passes(&format!("{}{noise}{rest}", &PAGE[..at]));
                }
            }
            for repeated in [
                "<",
                "<a ",
                "<a href='",
                "<!--",
                "<!--->-",
                "<script>",
                "<title></titl",
                "<svg>",
                "</svg>",
                "<svg><title>",
                "<template data-frosh-head=\"true\">",
                "<template data-frosh-partial-open=\"a:replace\">",
                "<frosh-html>",
                "<head>",
                "<x>",
            ] {
                let html = repeated.repeat(10_000);
                trace(&html);
                shell_ends(&html);
                crate::unwrap_document_element(html.clone());
                crate::split_head_elements(&html);
                let _ = crate::parse_partial_regions(&crate::materialize_partial_markers(&html));
                crate::inject_head_into_document(html);
                passes += 1;
            }
            Report {
                passes,
                seconds: started.elapsed().as_secs(),
            }
        }

        fn assert_report(Report { passes, seconds }: Report) -> Result<(), String> {
            if passes < 4_000 {
                return Err(format!("only {passes} inputs were tried"));
            }
            if seconds > 60 {
                return Err(format!("the passes took {seconds}s, which is not linear"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.wrapper-names/test]
    #[test]
    fn wrapper_names_are_elements_that_hold_markup() -> Result<(), String> {
        struct Report {
            usable: Vec<&'static str>,
        }

        fn produce() -> Report {
            let usable = [
                "div",
                "tbody",
                "g",
                "h1",
                "my-box",
                "x-a.b_c",
                "x-é",
                "",
                "-a",
                "1a",
                "Div",
                "div ",
                "div onclick=x",
                "a>b",
                "a/b",
                "a=b",
                "a\"b",
                "a\tb",
                "a\0b",
                "script",
                "style",
                "iframe",
                "object",
                "embed",
                "svg",
                "math",
                "textarea",
                "title",
                "template",
                "noscript",
                "base",
                "link",
                "meta",
                "img",
                "plaintext",
            ]
            .into_iter()
            .filter(|name| is_wrapper_name(name))
            .collect();
            Report { usable }
        }

        fn assert_report(Report { usable }: Report) -> Result<(), String> {
            if usable != ["div", "tbody", "g", "h1", "my-box", "x-a.b_c", "x-é"] {
                return Err(format!("unexpected wrappers: {usable:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
