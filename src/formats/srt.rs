use super::{Import, MAX_EXACT_MS, normalize_lines, unsigned};

pub(super) fn parse(source: &str) -> Import {
    let source = normalize_lines(source);
    let mut import = Import::default();
    let mut lines = source.lines().enumerate().peekable();
    while let Some((index, line)) = lines.next() {
        if line.trim().is_empty() {
            continue;
        }
        let header = if unsigned(line.trim()).is_some() {
            lines.next_if(|(_, line)| !line.trim().is_empty())
        } else {
            Some((index, line))
        };
        let range = header.and_then(|(index, line)| {
            let (start, end) = line.split_once("-->")?;
            let start = timestamp(start.trim())?;
            let end = timestamp(end.split_ascii_whitespace().next()?)?;
            (start < end).then_some((index + 1, start, end))
        });
        let Some((line, start, end)) = range else {
            import.warn(
                header.map_or(index, |(index, _)| index) + 1,
                "invalid SRT timing",
            );
            while lines.next_if(|(_, line)| !line.trim().is_empty()).is_some() {}
            continue;
        };
        while let Some((_, text)) = lines.next_if(|(_, line)| !line.trim().is_empty()) {
            import.add(line, unstyle(text), start, Some(end), Vec::new());
        }
    }
    import
}

fn timestamp(value: &str) -> Option<i64> {
    let (hours, rest) = value.split_once(':')?;
    let (minutes, rest) = rest.split_once(':')?;
    let (seconds, millis) = rest.split_once(',')?;
    if hours.len() < 2 || minutes.len() != 2 || seconds.len() != 2 || millis.len() != 3 {
        return None;
    }
    let minutes = unsigned(minutes)?;
    let seconds = unsigned(seconds)?;
    let millis = unsigned(millis)?;
    if minutes >= 60 || seconds >= 60 {
        return None;
    }
    unsigned(hours)?
        .checked_mul(3_600_000)?
        .checked_add(minutes * 60_000 + seconds * 1_000 + millis)
        .filter(|&time| time <= MAX_EXACT_MS)
}

fn unstyle(mut source: &str) -> String {
    let mut text = String::with_capacity(source.len());
    while let Some((prefix, rest)) = source.split_once('<') {
        text.push_str(prefix);
        if let Some(end) = rest.find(['<', '>'])
            && rest.as_bytes()[end] == b'>'
        {
            let tag = rest[..end].to_ascii_lowercase();
            let name = tag.strip_prefix('/').unwrap_or(&tag);
            if matches!(name, "b" | "i" | "u" | "s" | "font") || name.starts_with("font ") {
                source = &rest[end + 1..];
                continue;
            }
        }
        text.push('<');
        source = rest;
    }
    text.push_str(source);
    text
}
