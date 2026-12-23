//! What the server answers, and to whom it doesn't.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use common::{LOGIN, Machine, get, id, noise, raw, send};
use rampe_core::Kind;
use rampe_core::model::Target;
use rampe_core::server::Offer;
use rampe_core::store::{ReleaseRef, Store};
use rampe_server::{Access, Config, ConfigFile, Limits, Server};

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
    // Whoever reads that in a terminal or a log must not get more than text.
    let odd = send(
        address,
        "GET",
        "/",
        &["Tailscale-User-Login: a\u{9b}2J\"\u{202e}b"],
    );
    assert_eq!(odd.status, 403);
    assert!(
        odd.text().contains(r#"`a\u{9b}2J\"\u{202e}b`"#),
        "{}",
        odd.text()
    );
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
fn source_is_handed_out_like_a_build() {
    let machine = Machine::new();
    let plain = machine.publish("demo", "First", b"data");
    let project = machine.dir.path().join("project-demo");
    fs::write(project.join(".gitignore"), "out/\n").unwrap();
    for args in [&["init", "--quiet"] as &[&str], &["add", "."]] {
        let git = std::process::Command::new("git")
            .args(args)
            .current_dir(&project)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status();
        assert!(git.unwrap().success());
    }
    let release = machine.publish_as("demo", "Second", b"data", "[source]\n", None);
    let source = release.record().source().unwrap();
    let build = &release.record().build(&Target::current()).unwrap().sha256;
    let address = machine.serve_openly();
    let mut offered = offer(address).payloads;
    offered.sort();
    let mut expected = vec![build.clone(), source.sha256.clone()];
    expected.sort();
    assert_eq!(offered, expected);
    let path = format!("/v1/blobs/{}", source.sha256);
    let file = machine
        .store
        .root()
        .join("blobs")
        .join(source.sha256.as_str());
    let whole = get(address, &path);
    assert_eq!((whole.status, whole.body), (200, fs::read(&file).unwrap()));

    let page = |release: &rampe_core::release::Release| {
        let path = format!("/releases/demo/{}", release.record().release);
        get(address, &path).text()
    };
    assert!(page(&release).contains("Has source, "));
    assert!(!page(&plain).contains("source"));
    // It isn't something that this runs on.
    let (_, runs_on) = page(&release).split_once("Runs on").map(own).unwrap();
    let (list, _) = runs_on.split_once("</ul>").map(own).unwrap();
    assert!(!list.contains("source"), "{list}");

    // Without its source it can still be opened, and without its build not.
    fs::remove_file(&file).unwrap();
    assert_eq!(get(address, &path).status, 404);
    assert!(!page(&release).contains("Has source"));
    assert!(page(&release).contains("rampe://release"));
}

fn own((a, b): (&str, &str)) -> (String, String) {
    (a.to_owned(), b.to_owned())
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
    // A whole address leads to the same file, if it is one of this server.
    for (host, status) in [
        (address.to_string(), 200),
        ("elsewhere.example".into(), 421),
    ] {
        let absolute = get(address, &format!("http://{host}/v1/blobs/{hash}"));
        assert_eq!(absolute.status, status);
    }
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
fn pages_leave_out_what_is_not_for_people() {
    let machine = Machine::new();
    let target = Target::current();
    let action = |id: &str, more: &str| {
        format!(
            "[[action]]\nid = \"{id}\"\nlabel = \"The {id}\"\n{more}\nrun.{target}.command = [\"app\"]\n"
        )
    };
    let variant =
        |id: &str, more: &str| format!("[[variant]]\nid = \"{id}\"\nlabel = \"As {id}\"\n{more}\n");
    let more = [
        action("tour", ""),
        action("bench", "hidden = true"),
        variant("split", ""),
        variant("slow", "actions = [\"tour\", \"bench\"]"),
        variant("long", "actions = [\"bench\"]"),
    ]
    .concat();
    let release = machine.publish_as("demo", "First", b"data", &more, Some("<b>dusk</b> 4f2a"));
    let path = format!("/releases/demo/{}", release.record().release);
    let page = get(machine.serve_openly(), &path).text();
    assert!(
        page.contains("revision &lt;b&gt;dusk&lt;/b&gt; 4f2a<br>"),
        "{page}"
    );
    assert!(page.contains("As split<small>split</small>"), "{page}");
    assert!(
        page.contains("As slow<small>slow · only for The tour</small>"),
        "{page}"
    );
    for hidden in ["bench", "As long"] {
        assert!(!page.contains(hidden), "{hidden}: {page}");
    }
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
    let policy = good.header("content-security-policy").unwrap();
    for part in [
        "default-src 'none'",
        "base-uri 'none'",
        "form-action 'none'",
        "frame-ancestors 'none'",
    ] {
        assert!(policy.split("; ").any(|p| p == part), "{part}: {policy}");
    }
    assert_eq!(good.header("x-frame-options"), Some("DENY"));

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

/// A request with these `Host` lines and an allowed login.
fn with_hosts(address: SocketAddr, hosts: &[&str]) -> u16 {
    let mut request = format!("GET /v1/releases HTTP/1.1\r\nTailscale-User-Login: {LOGIN}\r\n");
    for host in hosts {
        request.push_str(&format!("Host: {host}\r\n"));
    }
    raw(
        address,
        format!("{request}Connection: close\r\n\r\n").as_bytes(),
    )
    .status
}

#[test]
fn only_known_names_are_answered() {
    let machine = Machine::new();
    let logins = || Access::logins(vec![LOGIN.into()]).unwrap();
    let address = machine.serve(logins());
    let port = address.port();
    let own = ["127.0.0.1", "localhost", "LocalHost", "[::1]"].map(|h| format!("{h}:{port}"));
    for host in &own {
        assert_eq!(with_hosts(address, &[host]), 200, "{host}");
    }
    let public = "build.example.com:8449";
    let bad: [&[&str]; 11] = [
        &[],
        &[""],
        &["evil.example"],
        &[&format!("evil.example:{port}")],
        &[&format!("127.0.0.1.evil.example:{port}")],
        &[&format!("localhost.:{port}")],
        &["127.0.0.1"],
        &["127.0.0.1:1"],
        &[&own[0], "evil.example"],
        &[&own[0], &own[0]],
        &[public],
    ];
    for hosts in bad {
        assert_eq!(with_hosts(address, hosts), 421, "{hosts:?}");
    }
    // Said before anything about logins or paths.
    let request = "GET /nothing HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n";
    let answer = raw(address, request.as_bytes());
    assert_eq!(answer.status, 421);
    assert!(!answer.text().contains("login"));

    let named = |url: &str| {
        let url = url.parse().unwrap();
        machine.serve_as(logins(), |server| server.known_as(&url))
    };
    let address = named("https://Build.example.com:8449");
    assert_eq!(with_hosts(address, &[public]), 200);
    assert_eq!(with_hosts(address, &[&address.to_string()]), 200);
    for host in [
        "build.example.com",
        "build.example.com:443",
        "example.com:8449",
    ] {
        assert_eq!(with_hosts(address, &[host]), 421, "{host}");
    }
    // The usual port may be left out on either side.
    for url in ["https://build.example.com", "https://build.example.com:443"] {
        let address = named(url);
        assert_eq!(with_hosts(address, &["build.example.com"]), 200);
        assert_eq!(with_hosts(address, &["build.example.com:443"]), 200);
        assert_eq!(with_hosts(address, &["build.example.com:80"]), 421);
    }
}

#[test]
fn web_pages_can_be_linked_to_but_cannot_use_the_rest() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    let record = release.record();
    let name = format!("demo/{}", record.release);
    let ask = |path: &str, site: &str| {
        send(address, "GET", path, &[&format!("Sec-Fetch-Site: {site}")]).status
    };
    for path in [
        "/v1/storage".to_owned(),
        "/v1/releases".to_owned(),
        "/v1/releases?after=00".to_owned(),
        format!("/v1/releases/{name}/release.json"),
        format!("/v1/blobs/{}", record.payloads[0].sha256),
    ] {
        for site in ["cross-site", "same-site", "same-origin", "", "none, none"] {
            assert_eq!(ask(&path, site), 403, "{path} {site}");
        }
        let both = ["Sec-Fetch-Site: none", "Sec-Fetch-Site: cross-site"];
        assert_eq!(send(address, "GET", &path, &both).status, 403);
        // Typed by the user, and a launcher.
        assert_eq!(ask(&path, "none"), 200);
        assert_eq!(get(address, &path).status, 200);
    }
    // A link in a chat leads to the pages.
    for path in ["/".to_owned(), format!("/releases/{name}")] {
        assert_eq!(ask(&path, "cross-site"), 200);
    }
}

/// Reads until the server closes, and says how long that took.
fn until_closed(mut stream: TcpStream) -> Duration {
    let start = Instant::now();
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    let _ = stream.read_to_end(&mut Vec::new());
    start.elapsed()
}

#[test]
fn silent_clients_have_to_go() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let limits = Limits {
        header: Duration::from_millis(300),
        silence: Duration::from_millis(300),
        connections: 1,
        ..Limits::default()
    };
    let address = machine.serve_as(Access::Unauthenticated, |server| server.with_limits(limits));
    let mut slow = TcpStream::connect(address).unwrap();
    slow.write_all(b"GET /health HT").unwrap();
    assert!(until_closed(slow) < Duration::from_secs(5));

    let mut report = TcpStream::connect(address).unwrap();
    let head = format!(
        "POST /v1/releases/demo/{}/runs/r1 HTTP/1.1\r\nHost: {address}\r\nRampe-Request: 1\r\nContent-Type: application/x-rampe-report\r\nContent-Length: 1000\r\nConnection: close\r\n\r\nbegin",
        release.record().release
    );
    report.write_all(head.as_bytes()).unwrap();
    assert!(until_closed(report) < Duration::from_secs(5));
    assert!(machine.store.runs().unwrap().is_empty());
    assert_eq!(get(address, "/health").status, 200);
}

#[test]
fn more_connections_than_allowed_wait() {
    let machine = Machine::new();
    let limits = Limits {
        connections: 2,
        ..Limits::default()
    };
    let address = machine.serve_as(Access::Unauthenticated, |server| server.with_limits(limits));
    let mut idle: Vec<_> = (0..2)
        .map(|_| TcpStream::connect(address).unwrap())
        .collect();
    std::thread::scope(|scope| {
        let third = scope.spawn(|| get(address, "/health").status);
        std::thread::sleep(Duration::from_millis(500));
        assert!(!third.is_finished());
        idle.pop();
        assert_eq!(third.join().unwrap(), 200);
    });
}
