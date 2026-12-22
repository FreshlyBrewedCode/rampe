//! `rampe://` links. A link only ever selects something, it never starts it.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Release(String),
}

/// `None` for anything that is not exactly a link Rampe knows.
pub fn parse(url: &str) -> Option<Link> {
    let id = url.strip_prefix("rampe://release/")?;
    let id = id.strip_suffix('/').unwrap_or(id);
    let ok = !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'));
    ok.then(|| Link::Release(id.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_a_release() {
        assert_eq!(
            parse("rampe://release/r-0198"),
            Some(Link::Release("r-0198".into()))
        );
        assert_eq!(parse("rampe://release/x/"), Some(Link::Release("x".into())));
    }

    #[test]
    fn refuses_everything_else() {
        for url in [
            "",
            "rampe://",
            "rampe://release/",
            "rampe://release/../x",
            "rampe://release/a/b",
            "rampe://release/a?play=1",
            "rampe://release/a%2e",
            "rampe://run/a",
            "http://release/a",
            "RAMPE://release/a",
        ] {
            assert_eq!(parse(url), None, "{url}");
        }
        assert_eq!(parse(&format!("rampe://release/{}", "a".repeat(65))), None);
    }
}
