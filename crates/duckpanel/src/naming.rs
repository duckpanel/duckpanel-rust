/// For apps that route by path, strip the query and fragment and mask ID-like segments.
pub fn route_name(route: &str) -> String {
    let path = route.split_once(['?', '#']).map_or(route, |(path, _)| path);
    if path.is_empty() {
        return "/".into();
    }
    path.split('/')
        .map(|s| if id_like(s) { "*" } else { s })
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn id_like(segment: &str) -> bool {
    let b = segment.as_bytes();
    if b.len() == 36
        && b.iter().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
    {
        return true;
    }
    b.iter().any(u8::is_ascii_digit)
        && (b.iter().all(u8::is_ascii_digit)
            || (b.len() >= 12 && b.iter().all(u8::is_ascii_hexdigit))
            || (b.len() >= 16
                && b.iter()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn routes() {
        for (route, expected) in [
            ("/orders/8841", "/orders/*"),
            ("/orders/8841?tab=items", "/orders/*"),
            ("/docs/v1/intro#top", "/docs/v1/intro"),
            ("/settings/profile", "/settings/profile"),
            ("/u/3f2a9c1e-8b7d-4c6a-9e5f-1a2b3c4d5e6f/edit", "/u/*/edit"),
            ("/blog/2024/12/my-post", "/blog/*/*/my-post"),
            ("/level_1", "/level_1"),
            ("/", "/"),
            ("?q", "/"),
        ] {
            assert_eq!(route_name(route), expected);
        }
    }

    #[test]
    fn ids() {
        for s in [
            "8841",
            "3f2a9c1e-8b7d-4c6a-9e5f-1a2b3c4d5e6f",
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "9fceb02d0ae598e95dc970b74767f19372d61af8",
            "abcDEF123456ghiJKL",
            "abcdef123456",
            "abcd_efgh-ijklm1",
        ] {
            assert!(id_like(s), "{s}");
        }
        for s in [
            "",
            "deadbeefcafe",
            "report-2024",
            "level_1",
            "v1",
            "٣٣",
            "１２",
            "abcdefghijklmno1.",
        ] {
            assert!(!id_like(s), "{s}");
        }
    }
}
