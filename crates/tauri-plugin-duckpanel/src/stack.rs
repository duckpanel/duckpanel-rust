use duckpanel::StackFrame;

pub fn parse(stack: &str) -> Vec<StackFrame> {
    stack
        .lines()
        .filter_map(|line| frame(line.trim()))
        .take(100)
        .collect()
}

fn cut(s: &str) -> String {
    let mut end = s.len().min(1024);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

fn suffix(location: &str) -> Option<(&str, u32)> {
    let (file, n) = location.rsplit_once(':')?;
    if file.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((file, n.parse().ok()?))
}

fn frame(line: &str) -> Option<StackFrame> {
    let (function, location) = if let Some(body) = line.strip_prefix("at ") {
        body.strip_suffix(')')
            .and_then(|s| s.split_once(" ("))
            .unwrap_or(("", body))
    } else {
        line.rsplit_once('@')?
    };
    let function = function.trim();
    let location = location.trim();
    if location.is_empty() {
        return None;
    }
    // Work from the right to retain URL schemes, ports and drive letters.
    let (file, line, column) = match suffix(location) {
        Some((prefix, last)) => match suffix(prefix) {
            Some((file, line)) => (file, Some(line), Some(last.saturating_sub(1))),
            None => (prefix, Some(last), None),
        },
        None => (location, None, None),
    };
    let file = cut(file);
    let in_app = file != "native"
        && !["node_modules", "[native code]", "<anonymous>"]
            .iter()
            .any(|marker| file.contains(marker));
    Some(StackFrame::new(
        (!function.is_empty()).then(|| cut(function)),
        Some(file),
        line,
        column,
        in_app,
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn engine_samples() {
        for (stack, file, column) in [
            (
                include_str!("../tests/fixtures/webkit.txt"),
                "[Command Line]",
                32,
            ),
            (include_str!("../tests/fixtures/v8.txt"), "[eval]", 23),
        ] {
            let frames = parse(stack);
            let f = &frames[0];
            assert_eq!(f.function.as_deref(), Some("load"));
            assert_eq!(f.file.as_deref(), Some(file));
            assert_eq!((f.line, f.column, f.in_app), (Some(1), Some(column), true));
            assert_eq!(frames[1].function.as_deref(), Some("openItem"));
        }
    }
    #[test]
    fn anonymous_and_limits() {
        assert!(parse("Error: bad\nnoise").is_empty());
        let frames =
            parse("@app.js:4\nat native\nf@[native code]\nat <anonymous>\nat node_modules/lib:2:0");
        assert!(frames[0].function.is_none());
        assert_eq!(frames[0].line, Some(4));
        assert!(frames[1..].iter().all(|f| !f.in_app));
        assert_eq!(frames[4].column, Some(0));
        let long = "界".repeat(400);
        let frames = parse(&format!("{long}@{long}\n").repeat(101));
        assert_eq!(frames.len(), 100);
        assert_eq!(frames[0].function.as_ref().unwrap().len(), 1023);
        assert_eq!(frames[0].file.as_ref().unwrap().len(), 1023);
    }
    #[test]
    fn fuzz_stacks() {
        let mut seed = 12345u32;
        let mut random = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed >> 16
        };
        let chars: Vec<_> = "at @:()\n01🦆界\0\r".chars().collect();
        for _ in 0..10000 {
            let input: String = (0..random() % 256)
                .map(|_| chars[random() as usize % chars.len()])
                .collect();
            assert!(parse(&input).len() <= 100);
        }
    }
}
