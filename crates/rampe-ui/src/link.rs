//! `rampe://` links. A link only ever shows something, it never starts it.

use rampe_core::model::Id;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// `rampe://release?key=…&app=…&release=…`. The key's fingerprint says which source it is
    /// from, because every launcher names its sources itself.
    Release { key: String, app: Id, release: Id },
    /// `rampe://source?…` invites to add a build server.
    Source,
}

/// `None` for anything that is not exactly a link Rampe knows.
pub fn parse(url: &str) -> Option<Link> {
    let (what, query) = url.strip_prefix("rampe://")?.split_once('?')?;
    // Some systems add a slash after the host when they pass a link on.
    match what.strip_suffix('/').unwrap_or(what) {
        "source" => Some(Link::Source),
        "release" => {
            let [mut key, mut app, mut release] = [None, None, None];
            for pair in query.split('&') {
                let (name, value) = pair.split_once('=')?;
                let place = match name {
                    "key" => &mut key,
                    "app" => &mut app,
                    "release" => &mut release,
                    _ => return None,
                };
                if place.replace(value).is_some() {
                    return None;
                }
            }
            let key = key.filter(|k| k.len() == 32 && k.chars().all(|c| c.is_ascii_hexdigit()))?;
            Some(Link::Release {
                key: key.to_ascii_lowercase(),
                app: app?.parse().ok()?,
                release: release?.parse().ok()?,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "00112233445566778899aabbccddeeff";

    #[test]
    fn accepts_a_release_in_any_order() {
        let expected = Link::Release {
            key: KEY.into(),
            app: "sunward".parse().unwrap(),
            release: "r1".parse().unwrap(),
        };
        for url in [
            format!("rampe://release?key={KEY}&app=sunward&release=r1"),
            format!("rampe://release/?release=r1&app=sunward&key={KEY}"),
        ] {
            assert_eq!(parse(&url), Some(expected.clone()), "{url}");
        }
        assert_eq!(parse("rampe://source?url=x&key=y"), Some(Link::Source));
    }

    #[test]
    fn refuses_everything_else() {
        for url in [
            "",
            "rampe://",
            "rampe://release",
            "rampe://release?",
            "rampe://release?app=a&release=b",
            "rampe://release?key=zz&app=a&release=b",
            "rampe://release?key=KEY&app=a&release=../b",
            "rampe://release?key=KEY&app=a&release=b%2e",
            "rampe://release?key=KEY&app=a&release=b&play=1",
            "rampe://release?key=KEY&app=a&app=a&release=b",
            "rampe://release/x?key=KEY&app=a&release=b",
            "rampe://run?key=KEY&app=a&release=b",
            "http://release?key=KEY&app=a&release=b",
            "RAMPE://release?key=KEY&app=a&release=b",
        ] {
            assert_eq!(parse(&url.replace("KEY", KEY)), None, "{url}");
        }
    }
}
