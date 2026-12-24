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

#[doc(hidden)]
pub fn endpoint_name(url: &str) -> Option<String> {
    parsed_endpoint_name(&url::Url::parse(url).ok()?)
}

pub(crate) fn parsed_endpoint_name(url: &url::Url) -> Option<String> {
    url.host_str()?;
    let mut name = url[url::Position::BeforeHost..url::Position::AfterPort].to_ascii_lowercase();
    name.push_str(&route_name(url.path()));
    Some(name)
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
    fn endpoints() {
        for (url, expected) in [
            (
                "https://api.example.com/users/8841/orders",
                "api.example.com/users/*/orders",
            ),
            (
                "https://API.Example.com/v1/users",
                "api.example.com/v1/users",
            ),
            ("https://api.example.com:443/a", "api.example.com/a"),
            (
                "http://localhost:8080/items/42?x=1#f",
                "localhost:8080/items/*",
            ),
            ("http://localhost:80/items", "localhost/items"),
            ("https://u:p@api.example.com/x", "api.example.com/x"),
            (
                "https://api.example.com/orders/3f2a9c1e-8b7d-4c6a-9e5f-1a2b3c4d5e6f",
                "api.example.com/orders/*",
            ),
            (
                "https://api.example.com/commits/9fceb02d0ae598e95dc970b74767f19372d61af8",
                "api.example.com/commits/*",
            ),
            (
                "https://api.example.com/files/deadbeefcafe",
                "api.example.com/files/deadbeefcafe",
            ),
            (
                "https://api.example.com/tokens/abcDEF123456ghiJKL",
                "api.example.com/tokens/*",
            ),
            (
                "https://api.example.com/v2/report-2024",
                "api.example.com/v2/report-2024",
            ),
            ("https://api.example.com", "api.example.com/"),
            (
                "https://api.example.com/search?q=1",
                "api.example.com/search",
            ),
            ("http://[::1]:8080/a/1", "[::1]:8080/a/*"),
            ("https://xn--bcher-kva.example", "xn--bcher-kva.example/"),
            ("https://bücher.example", "xn--bcher-kva.example/"),
        ] {
            assert_eq!(endpoint_name(url).as_deref(), Some(expected), "{url}");
        }
        for url in ["not a url", "mailto:x", ""] {
            assert_eq!(endpoint_name(url), None);
        }
    }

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
