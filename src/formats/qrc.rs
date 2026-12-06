use crate::{LyricFormat, ParseLyricsError, Syllable};

use super::{Import, MAX_EXACT_MS, normalize_lines, unsigned, xml};

pub(super) fn parse(source: &str) -> Result<Import, ParseLyricsError> {
    let mut import = Import::default();
    let (source, attribute_line) = if source.trim_start().starts_with('<') {
        let (payload, line) = xml_payload(source)?;
        (normalize_lines(&payload), Some(line))
    } else {
        (normalize_lines(source), None)
    };
    for (index, raw) in source.lines().enumerate() {
        let line = attribute_line.unwrap_or(index + 1);
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        if let Some((key, value)) = raw
            .strip_prefix('[')
            .and_then(|tag| tag.strip_suffix(']'))
            .and_then(|tag| tag.split_once(':'))
            .filter(|(key, _)| {
                !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_alphabetic())
            })
        {
            match key.to_ascii_lowercase().as_str() {
                "ti" => import.title = Some(value.trim().to_owned()),
                "ar" => import.artist = Some(value.trim().to_owned()),
                "offset" => match value.trim().parse() {
                    Ok(offset) => import.offset_ms = offset,
                    Err(_) => import.warn(line, "invalid QRC offset"),
                },
                _ => {}
            }
            continue;
        }
        let Some(((start, duration), body)) = raw
            .strip_prefix('[')
            .and_then(|raw| raw.split_once(']'))
            .and_then(|(tag, body)| timing(tag).map(|time| (time, body)))
        else {
            import.warn(
                line,
                "expected a QRC timing tag in plaintext or decrypted XML",
            );
            continue;
        };
        let end = start + duration;
        if end > MAX_EXACT_MS {
            import.warn(line, "QRC line timing is out of range");
            continue;
        }
        let end = (duration != 0).then_some(end);
        let (text, syllables) = words(body, start, end, &mut import, line);
        import.add(line, text, start, end, syllables);
    }
    let offset = i64::from(import.offset_ms);
    import.lyrics.retain_mut(|(line, lyric)| {
        lyric.start_ms -= offset;
        lyric.end_ms = lyric.end_ms.map(|end| end - offset);
        let in_range = (-MAX_EXACT_MS..=MAX_EXACT_MS).contains(&lyric.start_ms)
            && lyric.end_ms.is_none_or(|end| end <= MAX_EXACT_MS)
            && lyric
                .syllables
                .iter()
                .all(|word| lyric.start_ms + word.offset_ms <= MAX_EXACT_MS);
        if !in_range {
            import.diagnostics.push(crate::Diagnostic {
                line: *line,
                message: "QRC offset places timing out of range",
            });
        }
        in_range
    });
    Ok(import)
}

fn timing(value: &str) -> Option<(i64, i64)> {
    let (start, duration) = value.split_once(',')?;
    Some((unsigned(start)?, unsigned(duration)?))
}

fn words(
    body: &str,
    start: i64,
    end: Option<i64>,
    import: &mut Import,
    line: usize,
) -> (String, Vec<Syllable>) {
    let mut text = String::with_capacity(body.len());
    let mut syllables = Vec::new();
    let mut byte_start = 0;
    let mut cursor = 0;
    let mut previous = start;
    let mut invalid = false;
    for (open, _) in body.match_indices('(') {
        if open < cursor {
            continue;
        }
        let token = &body[open + 1..];
        let Some(close) = token.find(['(', ')']) else {
            break;
        };
        if token.as_bytes()[close] != b')' {
            continue;
        }
        let tag = &token[..close];
        let Some((word, duration)) = timing(tag) else {
            continue;
        };
        text.push_str(&body[cursor..open]);
        if word >= previous && end.is_none_or(|end| word < end) && word + duration <= MAX_EXACT_MS {
            if byte_start < text.len() {
                syllables.push(Syllable {
                    byte_start,
                    offset_ms: word - start,
                });
            }
            previous = word;
        } else {
            invalid = true;
        }
        cursor = open + close + 2;
        byte_start = text.len();
    }
    text.push_str(&body[cursor..]);
    if invalid {
        import.warn(line, "invalid or out-of-order QRC word timing");
        syllables.clear();
    }
    (text, syllables)
}

fn xml_payload(source: &str) -> Result<(String, usize), ParseLyricsError> {
    let format = LyricFormat::Qrc;
    let missing = || ParseLyricsError::Document {
        format,
        message: "expected a decrypted QrcInfos document with Lyric_1/LyricContent".into(),
    };
    let document = xml(source, format)?;
    let root = document.root_element();
    if !root.has_tag_name("QrcInfos") {
        return Err(missing());
    }
    let attribute = root
        .children()
        .find(|node| node.has_tag_name("LyricInfo"))
        .and_then(|info| info.children().find(|node| node.has_tag_name("Lyric_1")))
        .and_then(|node| node.attribute_node("LyricContent"))
        .ok_or_else(missing)?;
    let range = attribute.range_value();
    let line = document.text_pos_at(range.start).row as usize;
    let raw = source.get(range.clone()).ok_or_else(missing)?;
    if !raw.contains(['\r', '\n']) {
        return Ok((attribute.value().to_owned(), line));
    }

    // XML normalizes literal newlines in attributes to spaces. QRC uses them as lyric separators.
    let quote = char::from(source.as_bytes()[range.start - 1]);
    let raw = normalize_lines(raw).replace('\n', "&#10;");
    let escaped = format!("<content value={quote}{raw}{quote}/>");
    let document = xml(&escaped, format)?;
    let value = document
        .root_element()
        .attribute("value")
        .ok_or_else(missing)?;
    Ok((value.to_owned(), line))
}
