//! Pages for people, for reading on a phone or following a link from a chat. No scripts and
//! nothing from elsewhere. Everything a release says about itself is escaped.

use std::fmt;

use rampe_core::Error;
use rampe_core::link::Link;
use rampe_core::model::size_text;
use rampe_core::release::Release;
use rampe_core::source::Listing;
use rampe_core::store::Store;

/// Text for HTML, also inside a quoted attribute.
pub struct Escaped<T>(pub T);

impl<T: fmt::Display> fmt::Display for Escaped<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for c in self.0.to_string().chars() {
            match c {
                '&' => f.write_str("&amp;")?,
                '<' => f.write_str("&lt;")?,
                '>' => f.write_str("&gt;")?,
                '"' => f.write_str("&quot;")?,
                '\'' => f.write_str("&#39;")?,
                c => write!(f, "{c}")?,
            }
        }
        Ok(())
    }
}

const STYLE: &str = "
:root { color-scheme: light dark; --soft: light-dark(#5b6068, #a3a9b2); --line: light-dark(#dcdfe3, #33373d);
  --accent: light-dark(#1d5fb8, #7fb2f5); }
body { font: 1rem/1.5 system-ui, sans-serif; max-width: 42rem; margin: 0 auto; padding: 1.5rem 1rem 4rem;
  background: light-dark(#fff, #16181b); color: light-dark(#1b1d20, #e8eaed); overflow-wrap: anywhere; }
h1 { font-size: 1.5rem; line-height: 1.25; margin: 1rem 0 .25rem; }
h2 { font-size: 1rem; margin: 2rem 0 .5rem; }
a { color: var(--accent); }
ul { list-style: none; margin: 0; padding: 0; }
li { padding: .6rem 0; border-top: 1px solid var(--line); }
small, .soft { color: var(--soft); font-size: .875rem; }
li small { display: block; }
.notes { white-space: pre-wrap; margin: 1.25rem 0; }
.open { display: inline-block; margin: .75rem 0; padding: .6rem 1.1rem; border-radius: .5rem;
  background: var(--accent); color: light-dark(#fff, #10151c); text-decoration: none; font-weight: 600; }
pre { margin: .35rem 0 0; padding: .6rem .75rem; border: 1px solid var(--line); border-radius: .5rem;
  font-size: .875rem; white-space: pre-wrap; user-select: all; -webkit-user-select: all; }
.warning { padding: .75rem 1rem; border: 1px solid light-dark(#c0392b, #ff8a7a); border-radius: .5rem; }
";

/// `body` is HTML, `title` isn't.
fn page(title: &str, body: &str) -> String {
    let title = Escaped(title);
    format!(
        "<!doctype html>
<html lang=\"en\">
<meta charset=\"utf-8\">
<meta name=\"viewport\" content=\"width=device-width\">
<title>{title}</title>
<style>{STYLE}</style>
<body>
{body}
</body>
</html>
"
    )
}

fn time(release: &Release) -> String {
    let created = release.record().created;
    created.strftime("%Y-%m-%d %H:%M UTC").to_string()
}

pub fn list(title: &str, items: Vec<String>) -> String {
    match items.is_empty() {
        true => String::new(),
        false => format!("<h2>{title}</h2>\n<ul>\n{}\n</ul>\n", items.join("\n")),
    }
}

/// `downloads` is HTML.
pub fn index(listing: &Listing, downloads: &str) -> String {
    let mut body = "<h1>Releases</h1>\n".to_owned();
    let items: Vec<_> = listing
        .releases
        .iter()
        .map(|release| {
            let record = release.record();
            format!(
                "<li><a href=\"/releases/{}/{}\">{}</a><small>{} · {} · {}</small></li>",
                record.app.id,
                record.release,
                Escaped(&record.title),
                Escaped(&record.app.name),
                Escaped(&record.version),
                time(release)
            )
        })
        .collect();
    body.push_str(&match items.is_empty() {
        true => "<p class=\"soft\">Nothing was published here yet.</p>".to_owned(),
        false => format!("<ul>\n{}\n</ul>\n", items.join("\n")),
    });
    let refused = listing.refused.iter().map(|r| {
        format!(
            "<li>{}/{}<small>{}</small></li>",
            r.app,
            r.release,
            Escaped(&r.reason)
        )
    });
    body.push_str(&list("Refused", refused.collect()));
    body.push_str(downloads);
    page("Releases", &body)
}

pub fn release(store: &Store, release: &Release) -> String {
    let record = release.record();
    let link = Link::Release {
        key: release.key().id(),
        app: record.app.id.clone(),
        release: record.release.clone(),
    };
    // About what can be opened. Another release can have the same source and keep it here.
    let expired = record.builds().any(|p| !store.has_file(&p.sha256));
    let mut body = format!(
        "<a class=\"soft\" href=\"/\">All releases</a>
<h1>{}</h1>
<div class=\"soft\">{} · {} · {}</div>
",
        Escaped(&record.title),
        Escaped(&record.app.name),
        Escaped(&record.version),
        time(release)
    );
    body.push_str(&match expired {
        true => "<p class=\"soft\">The files of this release have expired.</p>\n".to_owned(),
        false => format!(
            "<a class=\"open\" href=\"{}\">Open in Rampe</a>\n",
            Escaped(link)
        ),
    });
    if let Some(checkout) = record.checkout.as_ref().filter(|_| record.is_only_branch()) {
        body.push_str(&format!(
            "<p class=\"soft\">It has no build. Rampe opens it as the branch {}, on a computer that has its project.</p>\n",
            Escaped(&checkout.branch)
        ));
    }
    if !record.notes.trim().is_empty() {
        let notes = Escaped(record.notes.trim_end());
        body.push_str(&format!("<div class=\"notes\">{notes}</div>\n"));
    }
    // The page is for people, and hidden actions are not. So it leaves out what is only for them.
    let shown: Vec<_> = record.actions.iter().filter(|a| !a.hidden).collect();
    let variants = record.variants.iter().filter_map(|v| {
        let of: Vec<_> = shown.iter().filter(|a| v.applies_to(&a.id)).collect();
        let labels: Vec<_> = of.iter().map(|a| a.label.as_str()).collect();
        let only = match labels.len() {
            0 => return None,
            some if some == shown.len() => String::new(),
            _ => format!(" · only for {}", Escaped(labels.join(", "))),
        };
        let label = Escaped(&v.label);
        Some(format!("<li>{label}<small>{}{only}</small></li>", v.id))
    });
    body.push_str(&list("Variants", variants.collect()));
    let builds = record.builds().filter_map(|p| {
        let (target, size) = (p.target.as_ref()?, size_text(p.size));
        Some(format!("<li>{target}<small>{size}</small></li>"))
    });
    body.push_str(&list("Runs on", builds.collect()));
    if let Some(source) = record.source().filter(|p| store.has_file(&p.sha256)) {
        let size = size_text(source.size);
        body.push_str(&format!("<p class=\"soft\">Has source, {size}</p>\n"));
    }
    let revision = record.revision.as_ref();
    let revision = revision.map(|r| format!("<br>revision {}", Escaped(r)));
    let branch = record.checkout.as_ref().map(|checkout| {
        let of = checkout.repository.as_ref();
        let of = of.map(|url| format!(" of {}", Escaped(url)));
        let of = of.unwrap_or_default();
        format!("<br>branch {}{of}", Escaped(&checkout.branch))
    });
    let commit = record.commit.as_ref().map(|c| {
        let changes = if c.dirty {
            ", with uncommitted changes"
        } else {
            ""
        };
        format!("<br>commit {}{changes}", Escaped(&c.id))
    });
    body.push_str(&format!(
        "<h2>Origin</h2>\n<div class=\"soft\">release {}{}{}{}<br>signed by {}</div>",
        record.release,
        branch.unwrap_or_default(),
        revision.unwrap_or_default(),
        commit.unwrap_or_default(),
        release.key().id()
    ));
    page(&record.title, &body)
}

/// Instead of a release that was changed after signing.
pub fn refused(why: &Error) -> String {
    let body = format!(
        "<a class=\"soft\" href=\"/\">All releases</a>
<h1>Refused</h1>
<p class=\"warning\">{}</p>
<p class=\"soft\">Launchers refuse it too. Publish it again.</p>",
        Escaped(why)
    );
    page("Refused", &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_is_only_text() {
        let text = Escaped("<b a=\"x\" b='y'>&amp;").to_string();
        assert_eq!(text, "&lt;b a=&quot;x&quot; b=&#39;y&#39;&gt;&amp;amp;");
    }
}
