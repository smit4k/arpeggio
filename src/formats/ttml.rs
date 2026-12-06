use roxmltree::Node;

use crate::{LyricFormat, ParseLyricsError, Syllable};

use super::{Import, MAX_EXACT_MS, xml};

const TTML: &str = "http://www.w3.org/ns/ttml";
const PARAMETER: &str = "http://www.w3.org/ns/ttml#parameter";
const METADATA: &str = "http://www.w3.org/ns/ttml#metadata";
const STYLING: &str = "http://www.w3.org/ns/ttml#styling";
const XML: &str = "http://www.w3.org/XML/1998/namespace";
const AMLL: &str = "http://www.example.com/ns/amll";
const APPLE: [&str; 2] = [
    "http://music.apple.com/lyric-ttml-internal",
    "http://itunes.apple.com/lyric-ttml-extensions",
];

pub(super) fn parse(source: &str) -> Result<Import, ParseLyricsError> {
    let format = LyricFormat::Ttml;
    let document = xml(source, format)?;
    let root = document.root_element();
    let invalid = |message: &str| ParseLyricsError::Document {
        format,
        message: message.into(),
    };
    if !is_tag(root, "tt") {
        return Err(invalid("expected a TTML tt element"));
    }
    if root
        .attribute((PARAMETER, "timeBase"))
        .is_some_and(|mode| mode != "media")
    {
        return Err(invalid("only the media time base is supported"));
    }
    let body = root
        .children()
        .find(|&node| is_tag(node, "body"))
        .ok_or_else(|| invalid("missing TTML body"))?;
    let apple = root
        .namespaces()
        .any(|ns| APPLE.contains(&ns.uri()) || ns.uri() == AMLL);
    let mode = APPLE.iter().find_map(|&ns| root.attribute((ns, "timing")));
    if mode.is_some_and(|mode| mode.eq_ignore_ascii_case("none")) {
        return Err(invalid("untimed Apple Music lyrics are unsupported"));
    }
    let mut parser = Parser {
        import: Import::default(),
        apple,
        words: !mode.is_some_and(|mode| mode.eq_ignore_ascii_case("line")),
        newlines: source.match_indices('\n').map(|(byte, _)| byte).collect(),
    };
    parser.import.title = root
        .children()
        .find(|&node| is_tag(node, "head"))
        .and_then(|head| {
            head.descendants()
                .find(|node| node.has_tag_name((METADATA, "title")))
        })
        .and_then(|title| title.text())
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned);
    parser.body(body, space(root, false));
    Ok(parser.import)
}

fn is_tag(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == name
        && node.tag_name().namespace().is_none_or(|ns| ns == TTML)
}

fn space(node: Node<'_, '_>, preserve: bool) -> bool {
    match node.attribute((XML, "space")) {
        Some("preserve") => true,
        Some("default") => false,
        _ => preserve,
    }
}

fn omitted(node: Node<'_, '_>) -> bool {
    matches!(
        node.attribute((METADATA, "role")),
        Some("x-translation" | "x-roman" | "x-bg")
    ) || matches!(
        node.attribute((STYLING, "ruby")),
        Some("text" | "textContainer" | "delimiter")
    )
}

struct Parser {
    import: Import,
    apple: bool,
    words: bool,
    newlines: Vec<usize>,
}

impl Parser {
    fn line(&self, node: Node<'_, '_>) -> usize {
        let byte = node.range().start;
        self.newlines.partition_point(|&newline| newline < byte) + 1
    }

    fn warn(&mut self, node: Node<'_, '_>, message: &'static str) {
        self.import.warn(self.line(node), message);
    }

    fn body(&mut self, body: Node<'_, '_>, preserve: bool) {
        let mut pending = vec![(body, Timing::default(), preserve)];
        while let Some((node, parent, preserve)) = pending.pop() {
            let paragraph = is_tag(node, "p");
            if omitted(node) || !(paragraph || is_tag(node, "body") || is_tag(node, "div")) {
                continue;
            }
            if node
                .attribute("timeContainer")
                .is_some_and(|mode| mode != "par")
            {
                self.warn(node, "unsupported TTML time container");
                continue;
            }
            let Some(timing) = Timing::resolve(node, parent, self.apple) else {
                self.warn(node, "invalid or unsupported TTML cue timing");
                continue;
            };
            let preserve = space(node, preserve);
            if paragraph {
                self.paragraph(node, timing, preserve);
            } else {
                pending.extend(node.children().rev().map(|child| (child, timing, preserve)));
            }
        }
    }

    fn paragraph(&mut self, node: Node<'_, '_>, timing: Timing, preserve: bool) {
        let start = timing.start.round() as i64;
        let end = timing.end.map(|end| end.round() as i64);
        if end.is_some_and(|end| end <= start) {
            self.warn(node, "TTML cue has no positive duration");
            return;
        }

        let line = self.line(node);
        let mut row = Row::default();
        let mut pending = Vec::new();
        pending.extend(
            node.children()
                .rev()
                .map(|child| (child, timing, None, preserve)),
        );
        while let Some((child, parent, mark, preserve)) = pending.pop() {
            if child.is_text() {
                let Some(text) = child.text() else { continue };
                if self.apple && !preserve && text.contains('\n') && text.trim().is_empty() {
                    continue;
                }
                if !row.append(text, preserve, mark) {
                    self.warn(child, "out-of-order TTML span timing");
                }
            } else if is_tag(child, "br") {
                let previous = std::mem::take(&mut row);
                self.import
                    .add(line, previous.text, start, end, previous.syllables);
            } else if is_tag(child, "span") && !omitted(child) {
                let preserve = space(child, preserve);
                let mut timing = parent;
                let mut mark = mark;
                // AMLL allows a spacer span whose timestamps are both zero.
                let spacer = child.children().all(|part| {
                    part.is_text() && part.text().is_some_and(|text| text.trim().is_empty())
                });
                if self.words && !spacer {
                    if child
                        .attribute("timeContainer")
                        .is_some_and(|mode| mode != "par")
                    {
                        self.warn(child, "unsupported TTML time container");
                    } else if let Some(resolved) = Timing::resolve(child, parent, self.apple) {
                        timing = resolved;
                        if child.attribute("begin").is_some() {
                            let offset = timing.start.round() as i64 - start;
                            if end.is_none_or(|end| start + offset < end) {
                                mark = Some(offset);
                            }
                        }
                    } else {
                        self.warn(child, "invalid or unsupported TTML span timing");
                    }
                }
                pending.extend(
                    child
                        .children()
                        .rev()
                        .map(|part| (part, timing, mark, preserve)),
                );
            }
        }
        self.import.add(line, row.text, start, end, row.syllables);
    }
}

#[derive(Clone, Copy, Default)]
struct Timing {
    start: f64,
    end: Option<f64>,
}

impl Timing {
    fn resolve(node: Node<'_, '_>, parent: Self, apple: bool) -> Option<Self> {
        let within_range = |value: f64| (0.0..=MAX_EXACT_MS as f64).contains(&value.round());
        let time = |attribute| match node.attribute(attribute) {
            Some(value) => expression(value, apple)
                .filter(|&value| within_range(value))
                .map(Some),
            None => Some(None),
        };
        let reference = if apple { 0.0 } else { parent.start };
        let start = time("begin")?.map_or(parent.start, |begin| reference + begin);
        let end = time("end")?.map(|end| reference + end);
        let duration = time("dur")?.map(|duration| start + duration);
        let end = end
            .into_iter()
            .chain(duration)
            .chain(parent.end)
            .reduce(f64::min);
        if start < parent.start
            || !within_range(start)
            || end.is_some_and(|end| end < start || !within_range(end))
        {
            return None;
        }
        Some(Self { start, end })
    }
}

fn expression(value: &str, apple: bool) -> Option<f64> {
    let value = value.trim();
    for (suffix, scale) in [
        ("ms", 1.0),
        ("s", 1_000.0),
        ("m", 60_000.0),
        ("h", 3_600_000.0),
    ] {
        if let Some(number) = value.strip_suffix(suffix) {
            return Some(decimal(number)? * scale);
        }
    }
    if let Some((prefix, seconds)) = value.rsplit_once(':') {
        let (hours, minutes) = match prefix.split_once(':') {
            Some((hours, minutes)) if (apple || hours.len() >= 2) && minutes.len() == 2 => {
                (super::unsigned(hours)?, super::unsigned(minutes)?)
            }
            None if apple => (0, super::unsigned(prefix)?),
            _ => return None,
        };
        if seconds.split('.').next()?.len() != 2 {
            return None;
        }
        let seconds = decimal(seconds)?;
        if minutes >= 60 || seconds >= 60.0 {
            return None;
        }
        return Some((hours as f64 * 3_600.0 + minutes as f64 * 60.0 + seconds) * 1_000.0);
    }
    if apple {
        return Some(decimal(value)? * 1_000.0);
    }
    None
}

fn decimal(value: &str) -> Option<f64> {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let valid = match value.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(value),
    };
    valid
        .then(|| value.parse::<f64>().ok())
        .flatten()
        .filter(|value| value.is_finite())
}

#[derive(Default)]
struct Row {
    text: String,
    syllables: Vec<Syllable>,
    space: bool,
}

impl Row {
    fn append(&mut self, text: &str, preserve: bool, mark: Option<i64>) -> bool {
        let start = self.text.len();
        if preserve {
            if self.space && !text.starts_with(xml_space) {
                self.text.push(' ');
            }
            self.space = false;
            self.text.push_str(text);
        } else {
            for character in text.chars() {
                if xml_space(character) {
                    self.space = !self.text.is_empty() && !self.text.ends_with(xml_space);
                } else {
                    if self.space {
                        self.text.push(' ');
                        self.space = false;
                    }
                    self.text.push(character);
                }
            }
        }
        let Some((offset_ms, byte_start)) =
            mark.zip(self.text[start..].find(|c: char| !c.is_whitespace()))
        else {
            return true;
        };
        if let Some(last) = self.syllables.last() {
            if offset_ms < last.offset_ms {
                return false;
            }
            if offset_ms == last.offset_ms {
                return true;
            }
        }
        self.syllables.push(Syllable {
            byte_start: start + byte_start,
            offset_ms,
        });
        true
    }
}

fn xml_space(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\n' | '\r')
}
