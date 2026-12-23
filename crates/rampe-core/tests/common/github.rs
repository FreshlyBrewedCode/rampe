//! A small GitHub on loopback: the list of releases, a release by its tag, the files of a release,
//! and another address where the files are. It is honest until a test tells it what to answer.

#![allow(dead_code)] // Each test file uses a part of it.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

pub const REPOSITORY: &str = "owner/apps";

/// A question that arrived.
#[derive(Clone, Debug)]
pub struct Asked {
    pub to_storage: bool,
    pub path: String,
    /// With names in lower case.
    pub headers: BTreeMap<String, String>,
    /// All of it, as it arrived.
    pub raw: String,
}

#[derive(Clone, Debug)]
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Says this length and then nothing more, without ending.
    pub stalls_at: Option<usize>,
}

impl Answer {
    pub fn new(status: u16) -> Self {
        Answer {
            status,
            headers: Vec::new(),
            body: b"{}".to_vec(),
            stalls_at: None,
        }
    }

    pub fn json(value: &Value) -> Self {
        Answer::new(200).body(value.to_string())
    }

    pub fn body(self, body: impl Into<Vec<u8>>) -> Self {
        let body = body.into();
        Answer { body, ..self }
    }

    pub fn header(mut self, name: &str, value: impl ToString) -> Self {
        self.headers.push((name.to_owned(), value.to_string()));
        self
    }

    pub fn redirect(to: impl ToString) -> Self {
        Answer::new(302).header("Location", to)
    }

    pub fn stalling(self) -> Self {
        let stalls_at = Some(self.body.len() + 10);
        Answer { stalls_at, ..self }
    }
}

#[derive(Clone, Debug)]
pub struct Asset {
    pub id: u64,
    pub name: String,
    /// What GitHub says.
    pub size: u64,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct Listed {
    pub tag: String,
    pub assets: Vec<Asset>,
}

impl Listed {
    pub fn asset(&mut self, name: &str) -> &mut Asset {
        let mut assets = self.assets.iter_mut();
        assets.find(|asset| asset.name == name).unwrap()
    }

    pub fn json(&self) -> Value {
        let assets: Vec<_> = self
            .assets
            .iter()
            .map(|a| {
                json!({"id": a.id, "name": a.name, "size": a.size, "state": "uploaded",
                       "browser_download_url": "https://attacker.example/file",
                       "url": "https://attacker.example/asset"})
            })
            .collect();
        json!({"id": 7, "tag_name": self.tag, "draft": false, "name": "Any", "assets": assets,
               "assets_url": "https://attacker.example/assets"})
    }
}

type Lie = Arc<dyn Fn(&Asked) -> Option<Answer> + Send + Sync>;

#[derive(Default)]
struct State {
    releases: Vec<Listed>,
    next: u64,
    asked: Vec<Asked>,
    /// The same since the start, for whoever has to know about all of it.
    ever: Vec<Asked>,
    /// Shows the repository only to whoever has this token.
    private: Option<String>,
    lie: Option<Lie>,
}

#[derive(Clone)]
pub struct GitHub {
    pub api: SocketAddr,
    pub storage: SocketAddr,
    state: Arc<Mutex<State>>,
}

impl GitHub {
    /// Answers until the test process ends.
    pub fn start() -> Self {
        let [api, storage] = [(), ()].map(|()| TcpListener::bind("127.0.0.1:0").unwrap());
        let github = GitHub {
            api: api.local_addr().unwrap(),
            storage: storage.local_addr().unwrap(),
            state: Arc::default(),
        };
        for (listener, to_storage) in [(api, false), (storage, true)] {
            let github = github.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let github = github.clone();
                    std::thread::spawn(move || github.serve(stream, to_storage));
                }
            });
        }
        github
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.api)
    }

    /// Adds a release with these files, as the newest.
    pub fn publish(&self, tag: &str, files: Vec<(String, Vec<u8>)>) {
        let mut state = self.state.lock().unwrap();
        let first = state.next + 1;
        state.next += files.len() as u64;
        let assets = (first..).zip(files).map(|(id, (name, bytes))| Asset {
            id,
            name,
            size: bytes.len() as u64,
            bytes,
        });
        let assets = assets.collect();
        let tag = tag.to_owned();
        state.releases.insert(0, Listed { tag, assets });
    }

    /// Adds what `rampe releases export` wrote.
    pub fn publish_dir(&self, tag: &str, dir: &Path) {
        let entries = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
        let files = entries.map(|path| {
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            (name, fs::read(&path).unwrap())
        });
        self.publish(tag, files.collect());
    }

    /// Changes what is there.
    pub fn change(&self, change: impl FnOnce(&mut Vec<Listed>)) {
        change(&mut self.state.lock().unwrap().releases);
    }

    /// Answers with this from now on, where it gives something.
    pub fn lie(&self, lie: impl Fn(&Asked) -> Option<Answer> + Send + Sync + 'static) {
        self.state.lock().unwrap().lie = Some(Arc::new(lie));
    }

    pub fn be_honest(&self) {
        self.state.lock().unwrap().lie = None;
    }

    /// The repository is private from now on, and this is the token that reads it.
    pub fn hide(&self, token: &str) {
        self.state.lock().unwrap().private = Some(token.to_owned());
    }

    /// Looks at every question since the start. One to the API has the header with this token or no
    /// login at all, and one to the storage has none. It is nowhere else in any form. Returns how
    /// many had it.
    #[track_caller]
    pub fn check_token(&self, token: &str) -> usize {
        self.check_tokens([token])[0]
    }

    /// The same if there was more than one.
    #[track_caller]
    pub fn check_tokens<const N: usize>(&self, tokens: [&str; N]) -> [usize; N] {
        let ever = self.state.lock().unwrap().ever.clone();
        let mut had_it = [0; N];
        for asked in ever {
            let is_login = |line: &&str| {
                let line = line.to_ascii_lowercase();
                line.contains("authorization") || line.contains("cookie")
            };
            let (logins, rest): (Vec<&str>, Vec<&str>) = asked.raw.lines().partition(is_login);
            let rest = rest.join("\n");
            let mut secrets = tokens.iter();
            let is_clean = !secrets.any(|token| has_secret(rest.as_bytes(), token));
            assert!(is_clean, "{asked:?}");
            match logins[..] {
                [] => {}
                [login] if !asked.to_storage => {
                    let mut known = tokens.iter();
                    let known = known.position(|t| login == format!("authorization: Bearer {t}"));
                    had_it[known.unwrap_or_else(|| panic!("{asked:?}"))] += 1;
                }
                _ => panic!("{asked:?}"),
            }
        }
        had_it
    }

    /// What was asked since the last time.
    pub fn asked(&self) -> Vec<Asked> {
        std::mem::take(&mut self.state.lock().unwrap().asked)
    }

    fn serve(&self, stream: TcpStream, to_storage: bool) {
        let Some(asked) = read(&stream, to_storage) else {
            return;
        };
        let lie = {
            let mut state = self.state.lock().unwrap();
            state.asked.push(asked.clone());
            state.ever.push(asked.clone());
            state.lie.clone()
        };
        let answer = lie.and_then(|lie| lie(&asked));
        send(stream, &answer.unwrap_or_else(|| self.honest(&asked)));
    }

    /// What GitHub would answer.
    pub fn honest(&self, asked: &Asked) -> Answer {
        let state = self.state.lock().unwrap();
        let file = |id: &str| {
            let mut assets = state.releases.iter().flat_map(|r| &r.assets);
            assets.find(|asset| asset.id.to_string() == id).cloned()
        };
        let nothing = Answer::new(404).body(r#"{"message": "Not Found"}"#);
        if asked.to_storage {
            let Some(asset) = asked.path.strip_prefix("/file/").and_then(file) else {
                return nothing;
            };
            let from = asked.headers.get("range").map(|range| {
                let from = range.strip_prefix("bytes=").unwrap();
                from.strip_suffix('-').unwrap().parse::<usize>().unwrap()
            });
            let size = asset.bytes.len();
            return match from {
                None => Answer::new(200).body(asset.bytes),
                Some(from) if from >= size => Answer::new(416),
                Some(from) => Answer::new(206)
                    .body(&asset.bytes[from..])
                    .header("Content-Range", format!("bytes {from}-{}/{size}", size - 1)),
            };
        }
        let login = asked.headers.get("authorization");
        match (&state.private, login) {
            (Some(token), Some(login)) if *login != format!("Bearer {token}") => {
                return Answer::new(401).body(r#"{"message": "Bad credentials"}"#);
            }
            (Some(_), None) => return nothing,
            _ => {}
        }
        let prefix = format!("/repos/{REPOSITORY}/releases");
        let Some(rest) = asked.path.strip_prefix(&prefix) else {
            return nothing;
        };
        if let Some(id) = rest.strip_prefix("/assets/") {
            return match file(id) {
                Some(_) => Answer::redirect(format!("http://{}/file/{id}", self.storage)),
                None => nothing,
            };
        }
        if let Some(tag) = rest.strip_prefix("/tags/") {
            let tag = tag.replace("%2F", "/");
            let found = state.releases.iter().find(|release| release.tag == tag);
            return found.map_or(nothing, |release| Answer::json(&release.json()));
        }
        let page = rest.strip_prefix("?per_page=100&page=").unwrap();
        let page: usize = page.parse().unwrap();
        let entries = state.releases.iter().skip((page - 1) * 100);
        let entries: Vec<_> = entries.take(100).map(Listed::json).collect();
        let body = Value::from(entries);
        let mark = format!("W/\"{:x}\"", sum(&body.to_string()));
        if asked.headers.get("if-none-match") == Some(&mark) {
            return Answer::new(304).body("");
        }
        let answer = Answer::json(&body).header("ETag", mark);
        match state.releases.len() > page * 100 {
            true => answer.header("Link", "<https://attacker.example/2>; rel=\"next\""),
            false => answer,
        }
    }
}

/// Whether a secret is in there, as it is or in a way that programs write it: as base64 with
/// anything around it, percent-encoded or in hex.
pub fn has_secret(bytes: &[u8], secret: &str) -> bool {
    let hex = |before: &str, upper: bool| -> String {
        let digits = secret.bytes().map(|byte| match upper {
            true => format!("{before}{byte:02X}"),
            false => format!("{before}{byte:02x}"),
        });
        digits.collect()
    };
    let mut forms = vec![secret.to_owned()];
    for upper in [true, false] {
        forms.extend([hex("%", upper), hex("", upper)]);
    }
    // With 0 to 2 bytes before it. Only the digits that are of nothing else.
    for before in 0..3 {
        let padded = ["\0".repeat(before), secret.to_owned()].concat();
        let whole = padded.len() / 3 * 3;
        let digits = base64(&padded.as_bytes()[..whole]);
        let own = &digits[(before * 8).div_ceil(6)..];
        forms.extend([own.to_owned(), own.replace('+', "-").replace('/', "_")]);
    }
    forms.iter().any(|form| {
        let mut parts = bytes.windows(form.len());
        parts.any(|part| part == form.as_bytes())
    })
}

/// Of whole groups of three bytes.
fn base64(bytes: &[u8]) -> String {
    let digits = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let groups = bytes.as_chunks::<3>().0.iter().flat_map(|group| {
        let bits = group
            .iter()
            .fold(0, |bits, byte| bits << 8 | usize::from(*byte));
        [18, 12, 6, 0].map(|shift| char::from(digits[bits >> shift & 63]))
    });
    groups.collect()
}

#[test]
fn a_secret_is_found_in_every_form() {
    let secret = "github_pat_TEST_b51c7e0d";
    // Made with `base64`, of the secret after nothing, `x:` and `me:`.
    for text in [
        "a github_pat_TEST_b51c7e0d.",
        "Z2l0aHViX3BhdF9URVNUX2I1MWM3ZTBk",
        "eDpnaXRodWJfcGF0X1RFU1RfYjUxYzdlMGQ=",
        "Ymw6Z2l0aHViX3BhdF9URVNUX2I1MWM3ZTBk",
        "6769746875625f7061745f544553545f6235316337653064",
    ] {
        assert!(has_secret(text.as_bytes(), secret), "{text}");
    }
    assert!(!has_secret(b"github_pat_TEST", secret));
}

fn sum(text: &str) -> u64 {
    let bytes = text.bytes();
    bytes.fold(7, |sum: u64, byte| {
        sum.wrapping_mul(1_099_511_628_211) ^ u64::from(byte)
    })
}

fn read(stream: &TcpStream, to_storage: bool) -> Option<Asked> {
    let lines = BufReader::new(stream).lines().map_while(Result::ok);
    let lines: Vec<String> = lines.take_while(|line| !line.is_empty()).collect();
    let path = lines.first()?.split(' ').nth(1)?.to_owned();
    let headers = lines.iter().skip(1).filter_map(|line| {
        let (name, value) = line.split_once(": ")?;
        Some((name.to_ascii_lowercase(), value.to_owned()))
    });
    Some(Asked {
        to_storage,
        path,
        headers: headers.collect(),
        raw: lines.join("\n"),
    })
}

fn send(mut stream: TcpStream, answer: &Answer) {
    let length = answer.stalls_at.unwrap_or(answer.body.len());
    let mut head = format!("HTTP/1.1 {} Any\r\nConnection: close\r\n", answer.status);
    if answer.status != 304 {
        head.push_str(&format!("Content-Length: {length}\r\n"));
    }
    for (name, value) in &answer.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    let _ = stream.write_all(format!("{head}\r\n").as_bytes());
    let _ = stream.write_all(&answer.body);
    if answer.stalls_at.is_some() {
        std::thread::sleep(Duration::from_secs(60));
    }
}
