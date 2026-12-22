//! Files besides the releases: who gets them, and what isn't one.

mod common;

use std::fs;
use std::os::unix::fs::symlink;

use common::{LOGIN, Machine, get, noise, send};
use rampe_server::Access;

const APP: &str = "Rampe-macos-arm64.tar.gz";

fn offer(machine: &Machine, name: &str, data: &[u8]) -> String {
    let file = machine.dir.path().join("offered");
    fs::write(&file, data).unwrap();
    let name = name.parse().unwrap();
    let download = machine.store.offer(&file, Some(name)).unwrap();
    download.sha256().unwrap()
}

#[test]
fn a_download_is_sent_whole_or_in_part() {
    let machine = Machine::new();
    let address = machine.serve_openly();
    let path = format!("/downloads/{APP}");
    assert_eq!(get(address, &path).status, 404);
    assert!(!get(address, "/").text().contains("Downloads"));

    let data = noise(1, 300_000);
    offer(&machine, APP, &data);
    let whole = get(address, &path);
    assert_eq!((whole.status, &whole.body), (200, &data));
    for (name, value) in [
        ("content-type", "application/octet-stream"),
        ("x-content-type-options", "nosniff"),
        ("accept-ranges", "bytes"),
        ("content-length", "300000"),
        (
            "content-disposition",
            "attachment; filename=\"Rampe-macos-arm64.tar.gz\"",
        ),
    ] {
        assert_eq!(whole.header(name), Some(value));
    }
    let head = send(address, "HEAD", &path, &[]);
    assert_eq!((head.status, head.body.len()), (200, 0));
    assert_eq!(head.header("content-length"), Some("300000"));

    let part = send(address, "GET", &path, &["Range: bytes=1000-1999"]);
    assert_eq!((part.status, &part.body[..]), (206, &data[1000..2000]));
    assert_eq!(part.header("content-range"), Some("bytes 1000-1999/300000"));
    let rest = send(address, "GET", &path, &["Range: bytes=299999-400000"]);
    assert_eq!((rest.status, &rest.body[..]), (206, &data[299_999..]));
    for beyond in ["bytes=300000-", "bytes=300000-300001", "bytes=-0"] {
        let beyond = send(address, "GET", &path, &[&format!("Range: {beyond}")]);
        assert_eq!((beyond.status, beyond.body.len()), (416, 0));
        assert_eq!(beyond.header("content-range"), Some("bytes */300000"));
    }

    machine.store.withdraw(&APP.parse().unwrap()).unwrap();
    assert_eq!(get(address, &path).status, 404);
}

#[test]
fn nothing_else_can_be_downloaded() {
    let machine = Machine::new();
    offer(&machine, "good", b"good");
    let downloads = machine.store.root().join("downloads");
    let secret = machine.dir.path().join("secret");
    fs::write(&secret, "secret").unwrap();
    symlink(&secret, downloads.join("outside")).unwrap();
    symlink("../keys", downloads.join("keys")).unwrap();
    symlink("good", downloads.join("inside")).unwrap();
    fs::create_dir(downloads.join("directory")).unwrap();
    fs::write(downloads.join("directory/file"), "secret").unwrap();
    fs::write(downloads.join(".hidden"), "secret").unwrap();
    fs::write(downloads.join("two words"), "secret").unwrap();
    let long = "a".repeat(129);
    fs::write(downloads.join(&long), "secret").unwrap();
    let address = machine.serve_openly();

    assert_eq!(get(address, "/downloads/good").text(), "good");
    for name in [
        "",
        ".",
        "..",
        "../format",
        "../keys/publish.key",
        "..%2fkeys%2fpublish.key",
        "%2e%2e/keys/publish.key",
        "%2e%2e%2fkeys%2fpublish.key",
        "%252e%252e%252fkeys%252fpublish.key",
        "..%c0%afkeys%c0%afpublish.key",
        "..\\keys\\publish.key",
        "..%5ckeys%5cpublish.key",
        "./good",
        "/good",
        "good/",
        "good/.",
        "good%00",
        "good%0a",
        "%67ood",
        "go+od",
        "good;x",
        "GOOD",
        "outside",
        "inside",
        "keys",
        "keys/publish.key",
        "directory",
        "directory/",
        "directory/file",
        ".hidden",
        "%2ehidden",
        "two%20words",
        "two+words",
        &long,
        &"a".repeat(5000),
    ] {
        for method in ["GET", "HEAD"] {
            let answer = send(address, method, &format!("/downloads/{name}"), &[]);
            assert!(matches!(answer.status, 400 | 404), "{method} {name}");
            assert!(!answer.text().contains("secret"), "{name}");
        }
    }
    assert_eq!(get(address, "/downloads").status, 404);
    let index = get(address, "/").text();
    for hidden in ["outside", "inside", "directory", "hidden", "words", &long] {
        assert!(!index.contains(hidden), "{hidden}");
    }
}

#[test]
fn only_an_allowed_login_gets_or_sees_one() {
    let machine = Machine::new();
    offer(&machine, APP, b"data");
    let address = machine.serve(Access::logins(vec![LOGIN.into()]).unwrap());
    let good = format!("Tailscale-User-Login: {LOGIN}");
    let bad = "Tailscale-User-Login: stranger@example.com";
    let refused: [&[&str]; 3] = [&[], &[bad], &[&good, bad]];
    for path in ["/", "/downloads/nothing", &format!("/downloads/{APP}")] {
        for headers in refused {
            for method in ["GET", "HEAD", "POST"] {
                let answer = send(address, method, path, headers);
                assert_eq!(answer.status, 403, "{method} {path} {headers:?}");
                assert!(!answer.text().contains("Rampe-macos"));
            }
        }
    }
    let path = format!("/downloads/{APP}");
    assert_eq!(send(address, "GET", &path, &[&good]).text(), "data");
}

#[test]
fn nothing_can_be_offered_or_withdrawn_from_afar() {
    let machine = Machine::new();
    offer(&machine, "good", b"good");
    let address = machine.serve_openly();
    let headers = [
        "Rampe-Request: 1",
        "Content-Type: application/json",
        "Content-Length: 2",
    ];
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        for name in ["good", "new", "good/remove"] {
            let answer = send(address, method, &format!("/downloads/{name}"), &headers);
            assert!(matches!(answer.status, 400 | 404 | 405), "{method} {name}");
        }
    }
    assert_eq!(get(address, "/downloads/good").text(), "good");
    assert_eq!(machine.store.downloads().unwrap().len(), 1);
}

#[test]
fn the_first_page_lists_them() {
    let machine = Machine::new();
    let sum = offer(&machine, APP, b"first");
    offer(&machine, "notes.txt", b"notes");
    let public = "https://build.example.com:8449".parse().unwrap();
    let address = machine.serve_as(Access::Unauthenticated, |server| server.known_as(&public));
    let page = |host: &str| {
        let request = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        common::raw(address, request.as_bytes())
    };
    let line = format!(
        "<pre>curl -fsSL https://build.example.com:8449/downloads/{APP} | tar -xz -C /Applications</pre>"
    );
    // The same for everybody, however they got here.
    for host in ["build.example.com:8449", &address.to_string()] {
        let text = page(host).text();
        assert!(text.contains(&format!("<a href=\"/downloads/{APP}\">{APP}</a>")));
        assert!(text.contains("5 B · 20"), "{text}");
        assert!(text.contains(&sum));
        assert!(text.contains(&line), "{text}");
        // Not for the other file.
        assert_eq!(text.matches("<pre>").count(), 1);
    }
    // Somebody could paste what the page says into a shell, so no request has a say in it.
    for odd in ["x;reboot", "$(reboot)", "other.example.com", ""] {
        let answer = page(odd);
        assert_eq!(answer.status, 421, "{odd}");
        assert!(!answer.text().contains("curl") && !answer.text().contains("reboot"));
    }
    // Without a public address it is the one where the server listens.
    let local = machine.serve_openly();
    let line = format!("curl -fsSL http://{local}/downloads/{APP}");
    assert!(get(local, "/").text().contains(&line));

    // The hash is remembered, but not beyond the file.
    let other = offer(&machine, APP, b"other");
    let text = get(address, "/").text();
    assert!(text.contains(&other) && !text.contains(&sum));
}

#[test]
fn only_the_servers_own_page_can_start_a_download() {
    let machine = Machine::new();
    offer(&machine, APP, b"data");
    let address = machine.serve_openly();
    let path = format!("/downloads/{APP}");
    // curl, an address that somebody typed, and the link on the first page.
    assert_eq!(get(address, &path).text(), "data");
    for site in ["none", "same-origin"] {
        let answer = send(address, "GET", &path, &[&format!("Sec-Fetch-Site: {site}")]);
        assert_eq!(answer.text(), "data", "{site}");
    }
    let own = "Sec-Fetch-Site: same-origin";
    let refused: [&[&str]; 4] = [
        &["Sec-Fetch-Site: cross-site"],
        &["Sec-Fetch-Site: same-site"],
        &["Sec-Fetch-Site: "],
        &[own, "Sec-Fetch-Site: cross-site"],
    ];
    for headers in refused {
        for path in [&path, "/downloads/nothing"] {
            let answer = send(address, "GET", path, headers);
            assert_eq!(answer.status, 403, "{headers:?}");
        }
    }
}
