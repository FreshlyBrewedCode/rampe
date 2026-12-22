//! What the server answers, and to whom it doesn't.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use common::{LOGIN, Machine, get, id, noise, send};
use rampe_core::Kind;
use rampe_core::server::Offer;
use rampe_core::store::{ReleaseRef, Store};
use rampe_server::{Access, Config, ConfigFile, Server};

fn offer(address: SocketAddr) -> Offer {
    serde_json::from_slice(&get(address, "/v1/releases").body).unwrap()
}

#[test]
fn only_this_machine_can_be_listened_on() {
    let dir = tempfile::tempdir().unwrap();
    for address in [
        "0.0.0.0:0",
        "[::]:0",
        "192.0.2.1:0",
        "100.64.0.1:0",
        "[::ffff:127.0.0.1]:0",
    ] {
        let config = Config {
            listen: address.parse().unwrap(),
            access: Access::Unauthenticated,
        };
        let store = Store::open(dir.path()).unwrap();
        let error = Server::bind(store, config).err().expect(address);
        assert_eq!(error.kind, Kind::Invalid);
        assert!(error.message.contains("tailscale serve"), "{error}");
    }
}

#[test]
fn somebody_must_be_allowed() {
    assert!(Access::logins(vec![]).is_err());
    for bad in ["", " ", "a b", "a,b", "a\nb", "é"] {
        assert!(
            Access::logins(vec![LOGIN.into(), bad.into()]).is_err(),
            "{bad:?}"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(ConfigFile::read(&store).unwrap(), ConfigFile::default());
    let path = dir.path().join("server.toml");
    fs::write(&path, format!("allow_logins = [\"{LOGIN}\"]\n")).unwrap();
    assert_eq!(ConfigFile::read(&store).unwrap().allow_logins, [LOGIN]);
    // A typo must not end in a server that allows something else than intended.
    fs::write(&path, format!("allow_login = [\"{LOGIN}\"]\n")).unwrap();
    assert_eq!(ConfigFile::read(&store).unwrap_err().kind, Kind::Invalid);
}

#[test]
fn every_path_needs_one_allowed_login() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let address =
        machine.serve(Access::logins(vec![LOGIN.into(), "other@example.com".into()]).unwrap());
    let record = release.record();
    let base = format!("/v1/releases/demo/{}", record.release);
    let paths = [
        "/",
        "/health",
        "/v1/releases",
        "/nothing",
        &format!("{base}/release.json"),
        &format!("{base}/release.sig"),
        &format!("/v1/blobs/{}", record.payloads[0].sha256),
        &format!("/releases/demo/{}", record.release),
    ];
    let good = format!("Tailscale-User-Login: {LOGIN}");
    let refused: [&[&str]; 11] = [
        &[],
        &["Tailscale-User-Login:"],
        &["Tailscale-User-Login: stranger@example.com"],
        &["Tailscale-User-Login: Someone@example.com"],
        &["Tailscale-User-Login: someone@example.com.evil.example"],
        &["Tailscale-User-Login: someone@example.com, stranger@example.com"],
        &["Tailscale-User-Login: \"someone@example.com\""],
        &["Tailscale-User-Name: someone@example.com"],
        // Twice is not "at least once", whichever of them another program would have believed.
        &[&good, &good],
        &[&good, "Tailscale-User-Login: stranger@example.com"],
        &["tailscale-user-login: stranger@example.com", &good],
    ];
    for path in paths {
        for headers in refused {
            for method in ["GET", "POST", "OPTIONS"] {
                let answer = send(address, method, path, headers);
                assert_eq!(answer.status, 403, "{method} {path} {headers:?}");
                assert!(!answer.text().contains("demo"));
            }
        }
        let expected = if path == "/nothing" { 404 } else { 200 };
        assert_eq!(
            send(address, "GET", path, &[&good]).status,
            expected,
            "{path}"
        );
    }
    let stranger = send(address, "GET", "/", refused[2]);
    assert!(stranger.text().contains("stranger@example.com"));
}

#[test]
fn a_store_is_served_byte_for_byte_without_the_private_key() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", &noise(1, 300_000));
    fs::remove_file(machine.store.root().join("keys/publish.key")).unwrap();
    let address = machine.serve_openly();

    let offered = offer(address);
    assert_eq!(offered.releases[0].app, id("demo"));
    assert_eq!(offered.releases[0].release, release.record().release);
    assert_eq!(
        offered.payloads,
        [release.record().payloads[0].sha256.clone()]
    );
    for name in ["release.json", "release.sig"] {
        let path = format!("/v1/releases/demo/{}/{name}", release.record().release);
        let answer = get(address, &path);
        assert_eq!(
            answer.body,
            fs::read(machine.record_dir(&release).join(name)).unwrap()
        );
    }
    let path = format!("/v1/blobs/{}", release.record().payloads[0].sha256);
    let file = fs::read(machine.blob(&release)).unwrap();
    let whole = get(address, &path);
    assert_eq!((whole.status, &whole.body), (200, &file));
    let part = send(address, "GET", &path, &["Range: bytes=1000-1999"]);
    assert_eq!((part.status, &part.body[..]), (206, &file[1000..2000]));
    let expected = format!("bytes 1000-1999/{}", file.len());
    assert_eq!(part.header("content-range"), Some(&*expected));
    let rest = send(address, "GET", &path, &["Range: bytes=200000-"]);
    assert_eq!((rest.status, &rest.body[..]), (206, &file[200_000..]));
    let beyond = send(address, "GET", &path, &["Range: bytes=99999999-"]);
    assert_eq!((beyond.status, beyond.body.len()), (416, 0));
    let head = send(address, "HEAD", &path, &[]);
    assert_eq!((head.status, head.body.len()), (200, 0));
    assert_eq!(
        head.header("content-length"),
        Some(&*file.len().to_string())
    );

    // Expired: the record is still there, the file isn't.
    fs::remove_file(machine.blob(&release)).unwrap();
    assert_eq!(get(address, &path).status, 404);
    assert!(offer(address).payloads.is_empty());
}

#[test]
fn paths_lead_nowhere_else() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let id = release.record().release.as_str();
    let address = machine.serve_openly();
    let hash = release.record().payloads[0].sha256.as_str();
    let paths = [
        "/keys/publish.key".to_owned(),
        "/v1/blobs/../keys/publish.key".to_owned(),
        "/v1/blobs/..%2fkeys%2fpublish.key".to_owned(),
        "/v1/blobs/%2e%2e/keys/publish.key".to_owned(),
        "/v1/blobs/".to_owned(),
        "/v1/blobs/.".to_owned(),
        "/v1/blobs/..".to_owned(),
        format!("/v1/blobs/{}", hash.to_uppercase()),
        format!("/v1/blobs/{hash}/"),
        format!("/v1/blobs/{hash}%00"),
        format!("/v1/blobs//{hash}"),
        format!("//v1/blobs/{hash}"),
        format!("/v1/blobs/./{hash}"),
        format!("/v1/../v1/blobs/{hash}"),
        format!("/v1/blobs/%{:x}{}", hash.as_bytes()[0], &hash[1..]),
        format!("/v1\\blobs\\{hash}"),
        format!("/v1/releases/demo/{id}/pinned"),
        format!("/v1/releases/demo/{id}/lease"),
        format!("/v1/releases/demo/{id}/../{id}/release.json"),
        format!("/v1/releases/demo/{id}/%72elease.json"),
        format!("/v1/releases/demo/{id}/release.json/"),
        format!("/v1/releases/../local/demo/{id}/release.json"),
        format!("/v1/releases/DEMO/{id}/release.json"),
        format!("/v1/releases/..%2flocal%2fdemo/{id}/release.json"),
        format!("/releases/demo/..%2f..%2f{id}"),
        format!("/releases/demo/{id}/.."),
        "/releases/%3Cscript%3E/x".to_owned(),
        "/v1/releases/".to_owned(),
        "/v1/%72eleases".to_owned(),
        "/index.html".to_owned(),
    ];
    for path in paths {
        let answer = get(address, &path);
        assert!(
            matches!(answer.status, 400 | 404),
            "{path}: {}",
            answer.head
        );
        assert!(!answer.text().contains("script"), "{path}");
    }
    // The host in an absolute address changes nothing.
    let absolute = get(
        address,
        &format!("http://elsewhere.example/v1/blobs/{hash}"),
    );
    assert_eq!(absolute.status, 200);
    for query in [
        "after=../x",
        "after=%2e",
        "after=a&after=b",
        "wait=1",
        "after",
    ] {
        let answer = get(address, &format!("/v1/releases?{query}"));
        assert_eq!(answer.status, 400, "{query}");
    }
    let long = format!("/v1/blobs/{}", "a".repeat(200_000));
    assert!(matches!(get(address, &long).status, 400 | 414 | 431));
    let line = format!("X: {}", "a".repeat(200_000));
    assert!(matches!(
        send(address, "GET", "/health", &[&line]).status,
        400 | 431
    ));
}

#[test]
fn nothing_can_be_changed_and_other_sites_learn_nothing() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    let path = format!(
        "/v1/releases/demo/{}/release.json",
        release.record().release
    );
    for method in [
        "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "CONNECT", "TRACE",
    ] {
        let headers = [
            "Origin: https://evil.example",
            "Access-Control-Request-Method: PUT",
            "Content-Length: 0",
        ];
        let answer = send(address, method, &path, &headers);
        assert!(matches!(answer.status, 400 | 403 | 405), "{method}");
        assert!(
            !answer.head.to_lowercase().contains("access-control"),
            "{method}"
        );
    }
    let answer = send(address, "GET", &path, &["Origin: https://evil.example"]);
    assert!(!answer.head.to_lowercase().contains("access-control"));
    assert_eq!(
        answer.header("cross-origin-resource-policy"),
        Some("same-origin")
    );
    assert_eq!(answer.header("x-content-type-options"), Some("nosniff"));
    assert!(machine.record_dir(&release).join("release.json").exists());
}

#[test]
fn pages_show_what_a_release_says_as_text() {
    let machine = Machine::new();
    let title = "<img src=x onerror=alert(1)> \"quoted\" & 'more'";
    let release = machine.publish("demo", title, b"data");
    let changed = machine.publish("demo", "Changed later", b"other");
    let path = machine.record_dir(&changed).join("release.json");
    let record = fs::read_to_string(&path).unwrap();
    fs::write(&path, record.replace("Changed later", "<b>Changed</b>")).unwrap();
    let address = machine.serve_openly();

    let page = |release: &rampe_core::release::Release| {
        get(
            address,
            &format!("/releases/demo/{}", release.record().release),
        )
    };
    let good = page(&release);
    assert_eq!(good.status, 200);
    let text = good.text();
    let link = format!(
        "rampe://release?key={}&amp;app=demo&amp;release={}",
        release.key().id(),
        release.record().release
    );
    assert!(text.contains(&link), "{text}");
    assert!(text.contains("&lt;script&gt;alert(&#39;notes&#39;)&lt;/script&gt;"));
    assert!(
        good.header("content-security-policy")
            .unwrap()
            .starts_with("default-src 'none'")
    );

    let refused = page(&changed);
    assert_eq!(refused.status, 500);
    assert!(refused.text().contains("changed after signing"));
    let index = get(address, "/").text();
    assert!(
        index
            .contains("&lt;img src=x onerror=alert(1)&gt; &quot;quoted&quot; &amp; &#39;more&#39;")
    );
    assert!(index.contains("changed after signing"));
    for text in [text, refused.text(), index] {
        for bad in ["<img", "<script", "<b>", "http://", "https://", "url("] {
            assert!(!text.contains(bad), "{bad} in {text}");
        }
    }
    assert_eq!(get(address, "/releases/demo/r1").status, 404);
}

#[test]
fn a_waiting_launcher_hears_of_a_change_at_once() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    let first = offer(address);
    let ask = |token: &str| {
        let start = Instant::now();
        let answer = get(address, &format!("/v1/releases?after={token}"));
        (start.elapsed(), answer)
    };
    let (_, other) = ask("00");
    assert_eq!(serde_json::from_slice::<Offer>(&other.body).unwrap(), first);

    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| ask(&first.token));
        std::thread::sleep(Duration::from_millis(700));
        assert!(!waiting.is_finished());
        machine.store.remove(&ReleaseRef::from(&release)).unwrap();
        let removed = Instant::now();
        let (_, answer) = waiting.join().unwrap();
        assert!(removed.elapsed() < Duration::from_secs(2));
        let changed: Offer = serde_json::from_slice(&answer.body).unwrap();
        assert!(changed.releases.is_empty());
        assert_ne!(changed.token, first.token);
    });
}

#[test]
fn garbage_does_not_end_the_server() {
    let machine = Machine::new();
    let address = machine.serve_openly();
    for garbage in [
        "\r\n\r\n\r\n\r\n",
        "GET\r\n\r\n",
        "\u{1}\u{2}\r\n\r\n",
        "GET / HTTP/9.9\r\n\r\n",
    ] {
        let mut stream = std::net::TcpStream::connect(address).unwrap();
        stream.write_all(garbage.as_bytes()).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        assert!(!answer.starts_with(b"HTTP/1.1 2"), "{garbage:?}");
    }
    assert_eq!(get(address, "/health").text(), "{\"ok\":true}");
}
