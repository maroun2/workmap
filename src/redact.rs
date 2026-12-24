//! Hide secrets in text before it is stored or printed.
//!
//! Hand-written forward passes, no regex and no backtracking: the time grows
//! linearly with the text. Each rule marks byte ranges; [`apply`] replaces them
//! and keeps every newline, so line numbers stay true.
//!
//! A value is hidden when its shape says so (known token prefixes, private key
//! blocks), when its place says so (`password=…`, `Authorization: …`, URL
//! userinfo, password options of common commands) or when it is long and
//! random enough on its own. Commit hashes, UUIDs, digests, store paths and
//! file names are left alone unless something names them as a secret.

const MARK: &str = "[redacted]";

/// Bytes of a value or token that a rule inspects; keeps every pass linear.
const LOOK: usize = 256;

type Cuts = Vec<(usize, usize)>;

/// Replace secret-looking parts of `s` with `[redacted]`.
pub fn redact(s: &str) -> String {
    let mut cuts = Cuts::new();
    key_blocks(s, &mut cuts);
    named_values(s, &mut cuts);
    url_secrets(s, &mut cuts);
    command_lines(s, &mut cuts);
    prefixed_tokens(s, &mut cuts);
    random_tokens(s, &mut cuts);
    apply(s, cuts)
}

fn apply(s: &str, mut cuts: Cuts) -> String {
    if cuts.is_empty() {
        return s.to_string();
    }
    cuts.sort_unstable();
    let mut out = String::with_capacity(s.len());
    let (mut done, mut i) = (0, 0);
    while i < cuts.len() {
        let (a, mut b) = cuts[i];
        while i + 1 < cuts.len() && cuts[i + 1].0 <= b {
            i += 1;
            b = b.max(cuts[i].1);
        }
        i += 1;
        out.push_str(&s[done..a]);
        for (n, line) in s[a..b].split('\n').enumerate() {
            if n > 0 {
                out.push('\n');
            }
            let kept = line.trim_end_matches('\r');
            if !kept.trim().is_empty() {
                out.push_str(MARK);
            }
            out.push_str(&line[kept.len()..]);
        }
        done = b;
    }
    out.push_str(&s[done..]);
    out
}

fn floor(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// At most the first [`LOOK`] bytes.
fn head(s: &str) -> &str {
    &s[..floor(s, LOOK)]
}

/// At most the last `n` bytes before `end`, on the same line.
fn before(s: &str, end: usize, n: usize) -> &str {
    let mut a = end.saturating_sub(n);
    while !s.is_char_boundary(a) {
        a += 1;
    }
    s[a..end].rsplit('\n').next().unwrap_or("")
}

/// The first two letters of a set of words, so that a pass can look up most
/// positions of a text in one step.
struct Starts([u128; 128]);

impl Starts {
    const fn new(words: &[&str]) -> Starts {
        let mut t = [0u128; 128];
        let mut i = 0;
        while i < words.len() {
            let w = words[i].as_bytes();
            t[w[0] as usize] |= 1 << w[1];
            i += 1;
        }
        Starts(t)
    }

    fn at(&self, a: u8, b: u8) -> bool {
        a < 128 && b < 128 && self.0[a as usize] & (1 << b) != 0
    }
}

// ------------------------------------------------------------------ private keys

/// `-----BEGIN … PRIVATE KEY-----` up to its END line. A block cut off before
/// END loses the base64 that follows the header.
fn key_blocks(s: &str, cuts: &mut Cuts) {
    let mut from = 0;
    let mut next_end: Option<Option<usize>> = None;
    while let Some(i) = s[from..].find("-----BEGIN ") {
        let start = from + i + "-----BEGIN ".len();
        from = start;
        let label_end = match head(&s[start..]).find("-----") {
            Some(j) => start + j,
            None => continue,
        };
        if !s[start..label_end].contains("PRIVATE KEY") {
            continue;
        }
        let body = label_end + 5;
        let end = match next_end {
            Some(Some(e)) if e >= body => Some(e),
            Some(None) => None,
            _ => {
                let e = s[body..].find("-----END ").map(|j| body + j);
                next_end = Some(e);
                e
            }
        };
        let stop = match end {
            Some(e) => e,
            None => cut_off_body(s, body),
        };
        if stop > body {
            let inner = &s[body..stop];
            // Leave the separators around the body so the framing stays readable.
            let lead = inner.len() - inner.trim_start_matches(|c: char| c.is_whitespace()).len();
            let lead = lead + if inner[lead..].starts_with("\\n") { 2 } else { 0 };
            let trimmed = inner.trim_end();
            let trimmed = trimmed.strip_suffix("\\n").unwrap_or(trimmed);
            if trimmed.len() > lead {
                cuts.push((body + lead, body + trimmed.len()));
            }
        }
        from = stop.max(body);
    }
}

/// End of the base64-looking words that follow a header without an END line.
fn cut_off_body(s: &str, body: usize) -> usize {
    let b = s.as_bytes();
    let (mut i, mut stop) = (body, body);
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'\\') {
            i += if b[i] == b'\\' { 2 } else { 1 };
        }
        let a = i;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'+' | b'/' | b'=')) {
            i += 1;
        }
        if i - a < 16 || (i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'\\' && b[i] != b'"') {
            return stop;
        }
        stop = i;
    }
}

// ------------------------------------------------------------------ named values

#[derive(Clone, Copy, PartialEq)]
enum Name {
    Password,
    Token,
    Header,
    Cookie,
    /// `OPENAI_KEY`: only a random-looking value counts.
    Key,
}

#[derive(Clone, Copy, PartialEq)]
enum How {
    /// `NAME=value` in capitals, as in env files.
    Env,
    /// `--name value`.
    Flag,
    Quoted,
    /// `name: value` / `name = value` without quotes.
    Bare,
    /// `the password is value`.
    Prose,
}

/// Words after the secret word that make the name describe something else.
const NOT_A_VALUE: [&str; 39] = [
    "count",
    "path",
    "file",
    "files",
    "url",
    "uri",
    "dir",
    "name",
    "type",
    "kind",
    "len",
    "length",
    "limit",
    "expiry",
    "expires",
    "ttl",
    "endpoint",
    "field",
    "env",
    "var",
    "id",
    "ids",
    "ref",
    "command",
    "cmd",
    "policy",
    "reset",
    "prompt",
    "regex",
    "pattern",
    "expiration",
    "timeout",
    "source",
    "provider",
    "method",
    "mode",
    "stdin",
    "authentication",
    "sock",
];

/// Lowercase words of `db_password`, `apiKey`, `X-Amz-Signature`, `a.secret`.
fn words(name: &str) -> Vec<String> {
    let c: Vec<char> = name.chars().collect();
    let mut out = vec![String::new()];
    for (i, &ch) in c.iter().enumerate() {
        if matches!(ch, '_' | '-' | '.') {
            out.push(String::new());
            continue;
        }
        let camel = i > 0 && ch.is_ascii_uppercase() && (c[i - 1].is_ascii_lowercase() || (c[i - 1].is_ascii_uppercase() && c.get(i + 1).is_some_and(|n| n.is_ascii_lowercase())));
        if camel {
            out.push(String::new());
        }
        if let Some(w) = out.last_mut() {
            w.push(ch.to_ascii_lowercase());
        }
    }
    out.retain(|w| !w.is_empty());
    out
}

/// A name can only be a secret one when it holds one of these.
const NAME_WORDS: [&str; 11] = ["auth", "bearer", "cookie", "credential", "heslo", "key", "pass", "pwd", "secret", "sig", "token"];
static NAME_STARTS: Starts = Starts::new(&NAME_WORDS);

fn has_name_word(rest: &[u8]) -> bool {
    rest.len() > 2 && NAME_STARTS.at(rest[0] | 32, rest[1] | 32) && NAME_WORDS.iter().any(|w| rest.get(..w.len()).is_some_and(|x| x.eq_ignore_ascii_case(w.as_bytes())))
}

fn classify(name: &str, previous: &str) -> Option<Name> {
    let w = words(name.trim_matches(['-', '.', '_']));
    let pair = |a: &str| ["api", "access", "secret", "private", "account", "auth", "app", "master", "encryption", "client", "signing"].contains(&a);
    let mut found = None;
    for (i, x) in w.iter().enumerate() {
        let x = x.as_str();
        let kind = if matches!(x, "password" | "passwd" | "pwd" | "pass" | "passphrase" | "heslo") || x.ends_with("password") || x.ends_with("passwd") {
            Some(Name::Password)
        } else if x == "authorization" {
            Some(Name::Header)
        } else if x == "cookie" {
            Some(Name::Cookie)
        } else if matches!(x, "token" | "secret" | "bearer" | "signature" | "sig" | "credential" | "credentials" | "accountkey" | "accesskey" | "secretkey" | "privatekey")
            || x.ends_with("token")
            || x.ends_with("secret")
            || x.ends_with("apikey")
            || (x == "key" && pair(if i > 0 { w[i - 1].as_str() } else { previous }))
        {
            Some(Name::Token)
        } else {
            None
        };
        if kind.is_some() {
            found = kind.map(|k| (i, k));
        }
    }
    let caps = !name.bytes().any(|c| c.is_ascii_lowercase()) && name.contains('_');
    let public = w.iter().any(|x| x == "public" || x == "publishable");
    if found.is_none() && caps && !public && w.len() > 1 && w.last().is_some_and(|x| x == "key") {
        return Some(Name::Key);
    }
    let (i, kind) = found?;
    w[i + 1..].iter().all(|x| !NOT_A_VALUE.contains(&x.as_str())).then_some(kind)
}

fn is_name_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.')
}

fn skip_blank(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
        i += 1;
    }
    i
}

/// Ends of values already scanned, so that repeated names cost nothing extra.
#[derive(Default)]
struct Ends {
    bare: (usize, usize),
    quoted: (usize, usize, u8),
}

struct Value {
    start: usize,
    end: usize,
    quoted: bool,
}

fn value_at(s: &str, mut i: usize, ends: &mut Ends) -> Value {
    let b = s.as_bytes();
    let escaped = b.get(i) == Some(&b'\\') && matches!(b.get(i + 1), Some(b'"' | b'\''));
    if escaped {
        i += 1;
    }
    if let Some(&q @ (b'"' | b'\'' | b'`')) = b.get(i) {
        let start = i + 1;
        let end = if ends.quoted.2 == q && start > ends.quoted.0 && start <= ends.quoted.1 {
            ends.quoted.1
        } else {
            let e = b[start..].iter().position(|&c| c == q || c == b'\n').map_or(b.len(), |p| start + p);
            ends.quoted = (start, e, q);
            e
        };
        let end = if escaped && end > start && b.get(end) == Some(&q) && b[end - 1] == b'\\' { end - 1 } else { end };
        return Value { start, end, quoted: true };
    }
    let end = if i >= ends.bare.0 && i < ends.bare.1 {
        ends.bare.1
    } else {
        let e = b[i..].iter().position(|&c| c.is_ascii_whitespace() || matches!(c, b'"' | b'\'' | b'`' | b',' | b';' | b'&' | b'<' | b'>' | b'|' | b'\\')).map_or(b.len(), |p| i + p);
        ends.bare = (i, e);
        e
    };
    let mut v = Value { start: i, end, quoted: false };
    let least = v.start.max(v.end.saturating_sub(16));
    while v.end > least && matches!(b[v.end - 1], b')' | b']' | b'}' | b':' | b'.') {
        v.end -= 1;
    }
    v
}

fn is_variable(v: &str) -> bool {
    let ident = |t: &str| !t.is_empty() && t.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_');
    // `$dbPassword` is a variable, `$RbGhj1KGu` is a password that starts with `$`.
    let random = |t: &str| t.bytes().any(|c| c.is_ascii_digit()) && t.bytes().any(|c| c.is_ascii_uppercase()) && t.bytes().any(|c| c.is_ascii_lowercase());
    v.starts_with("${")
        || v.starts_with("$(")
        || v.starts_with("{{")
        || v.strip_prefix('$').is_some_and(|t| ident(t) && !random(t))
        || v.strip_prefix('%').and_then(|t| t.strip_suffix('%')).is_some_and(ident)
}

/// `--verbose` or `-x`, not a password that starts with a dash.
fn is_option(v: &str) -> bool {
    v.starts_with('-') && v.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'=')
}

fn is_placeholder(v: &str) -> bool {
    let l = head(v).to_ascii_lowercase();
    matches!(l.as_str(), "none" | "null" | "nil" | "true" | "false" | "changeme" | "required" | "optional" | "example" | "password" | "passwd" | "secret" | "token" | "string" | "value" | "undefined" | "hidden" | "todo")
        || l.starts_with('<')
        || l.starts_with('[')
        || l.contains("xxxxx")
        || l.starts_with("your")
        || l.contains("[redacted")
        // `abc...` as written in docs; a long value that ends in dots is not one.
        || (v.len() <= 12 && (l.starts_with("...") || l.ends_with("...") || v.ends_with('…')))
        || l.bytes().all(|c| Some(c) == l.bytes().next())
}

fn is_path(v: &str) -> bool {
    let v = head(v);
    if v.starts_with("./") || v.starts_with("../") || v.starts_with("~/") {
        return true;
    }
    v.starts_with('/') && v[1..].split('/').any(|seg| seg.len() >= 3 && seg.bytes().all(|c| c.is_ascii_lowercase()))
}

/// Share of letters and digits that sit inside pronounceable lowercase runs:
/// high for identifiers and prose, low for random strings.
fn wordish(v: &str) -> f32 {
    let (mut inside, mut total, mut run, mut vowel, mut cap) = (0, 0, 0, false, 0);
    for c in head(v).bytes().chain(std::iter::once(b' ')) {
        if c.is_ascii_lowercase() {
            run += 1;
            vowel |= b"aeiouy".contains(&c);
            total += 1;
            continue;
        }
        if run + cap >= 3 && vowel {
            inside += run + cap;
        }
        (run, vowel) = (0, false);
        cap = usize::from(c.is_ascii_uppercase());
        total += usize::from(c.is_ascii_alphanumeric());
    }
    inside as f32 / total.max(1) as f32
}

/// How often neighbouring letters and digits change class (lower, upper,
/// digit): about 0.6 for random strings, under 0.3 for words and names.
fn turns(v: &str) -> f32 {
    let (mut changes, mut pairs, mut last) = (0u32, 0u32, 0u8);
    for c in head(v).bytes() {
        let class = match c {
            b'a'..=b'z' => 1,
            b'A'..=b'Z' => 2,
            b'0'..=b'9' => 3,
            _ => 0,
        };
        if class != 0 && last != 0 {
            pairs += 1;
            changes += u32::from(class != last);
        }
        last = class;
    }
    changes as f32 / pairs.max(1) as f32
}

/// Lower case, upper case and a digit all present.
fn three_classes(v: &str) -> bool {
    let h = head(v).as_bytes();
    h.iter().any(u8::is_ascii_lowercase) && h.iter().any(u8::is_ascii_uppercase) && h.iter().any(u8::is_ascii_digit)
}

/// `config.auth_token`, `process.env.KEY`: member access, not a literal.
fn is_member_chain(v: &str) -> bool {
    let shaped = v.contains('.') && v.split('.').all(|seg| seg.bytes().next().is_some_and(|c| c.is_ascii_alphabetic() || c == b'_') && seg.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'));
    shaped && (!v.bytes().any(|c| c.is_ascii_digit()) || (wordish(v) > 0.6 && turns(v) < 0.35))
}

fn hides(v: &str, name: Name, how: How) -> bool {
    let min = match (name, how) {
        (_, How::Prose) => 8,
        (Name::Password, _) => 4,
        _ => 6,
    };
    if v.len() < min || is_variable(v) || is_placeholder(v) || is_path(v) {
        return false;
    }
    let h = head(v);
    let digit = h.bytes().any(|c| c.is_ascii_digit());
    if name == Name::Key {
        return how != How::Prose && v.len() >= 16 && digit && !h.contains(['(', '[', '{', '/']) && !is_uuid(h) && (wordish(h) <= 0.6 || (three_classes(h) && turns(h) >= 0.3));
    }
    match how {
        How::Env => !h.starts_with(['{', '(']),
        How::Flag => !is_option(h) && !h.starts_with(['{', '(']),
        How::Quoted => !h.contains(' ') || (name == Name::Password && v.len() <= 64),
        How::Bare => {
            // `ourSecret: Uint8Array` declares a type.
            let typed = ["Uint", "Int", "Float", "BigInt", "BigUint"].iter().any(|t| h.starts_with(t)) && h.ends_with("Array");
            let identifier = h.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') && wordish(h) > 0.6 && turns(h) < 0.35;
            !h.contains(['(', '[', '{']) && h.bytes().any(|c| !c.is_ascii_alphabetic() && !matches!(c, b'_' | b'.' | b'-')) && !is_member_chain(h) && !identifier && !typed
        }
        How::Prose => {
            let date = h.len() > 4 && h.as_bytes()[..4].iter().all(u8::is_ascii_digit) && h.as_bytes()[4] == b'-';
            const EXT: [&str; 22] = ["rs", "md", "py", "js", "ts", "json", "toml", "yaml", "yml", "txt", "sh", "go", "env", "nix", "lock", "log", "html", "css", "pdf", "jpg", "png", "db"];
            let file = h.rsplit_once('.').is_some_and(|(a, e)| !a.is_empty() && EXT.contains(&e));
            let symbols = h.bytes().any(|c| !c.is_ascii_alphanumeric() && !matches!(c, b'_' | b'.' | b'-'));
            let words = wordish(h);
            digit && h.bytes().any(|c| c.is_ascii_alphabetic()) && !date && !file && !h.contains(['/', ':', '(', '[', '{', '=']) && (symbols || words <= 0.45 || (three_classes(h) && words <= 0.75))
        }
    }
}

/// Values that follow a name saying they are secret.
fn named_values(s: &str, cuts: &mut Cuts) {
    let b = s.as_bytes();
    let mut ends = Ends::default();
    let mut i = 0;
    while i < b.len() {
        if !has_name_word(&b[i..]) {
            i += 1;
            continue;
        }
        // The whole name around the word; longer than 80 is not a name.
        let back = b[..i].iter().rev().take(81).take_while(|&&c| is_name_byte(c)).count();
        let a = i - back;
        while i < b.len() && is_name_byte(b[i]) {
            i += 1;
        }
        if i - a > 80 {
            continue;
        }
        // The word before, for `api key` and `secret key`.
        let spaced = a > 1 && b[a - 1] == b' ';
        let len = if spaced { b[..a - 1].iter().rev().take(17).take_while(|&&c| is_name_byte(c)).count() } else { 0 };
        let previous = if len > 0 && len <= 16 { s[a - 1 - len..a - 1].to_ascii_lowercase() } else { String::new() };
        let Some(name) = classify(&s[a..i], &previous) else { continue };
        after_name(s, a, i, name, &mut ends, cuts);
    }
}

fn after_name(s: &str, a: usize, end: usize, name: Name, ends: &mut Ends, cuts: &mut Cuts) {
    let b = s.as_bytes();
    let text = &s[a..end];
    // Closing quotes and brackets between the name and its separator.
    let mut i = end;
    while i < b.len() && i < end + 4 && matches!(b[i], b'"' | b'\'' | b'\\' | b']') {
        i += 1;
    }
    let j = skip_blank(b, i);
    let rest = &b[j..];
    let sep = if rest.starts_with(b"=>") || rest.starts_with(b":=") {
        2
    } else if rest.starts_with(b"==") || rest.starts_with(b"::") {
        return;
    } else if matches!(rest.first(), Some(b'=' | b':')) {
        1
    } else {
        0
    };
    if sep == 0 {
        // `--token X`, `password is X`, `Bearer X`.
        if j == i {
            return;
        }
        let flag = text.starts_with('-');
        let mut k = j;
        if !flag {
            for _ in 0..3 {
                let w = k + b[k..].iter().take(8).take_while(|c| c.is_ascii_alphabetic()).count();
                if w == k || !matches!(&s[k..w], "is" | "was" | "are" | "je" | "to" | "of" | "here") {
                    break;
                }
                k = skip_blank(b, w);
            }
        }
        let v = value_at(s, k, ends);
        let how = if flag { How::Flag } else { How::Prose };
        if hides(&s[v.start..v.end], name, how) {
            cuts.push((v.start, v.end));
        }
        return;
    }
    let k = skip_blank(b, j + sep);
    // `acme/secret-tool:README.md` is a path or reference, not a key and value.
    if sep == 1 && b[j] == b':' && j == end && k == j + 1 && a > 0 && b[a - 1] == b'/' {
        return;
    }
    if name == Name::Cookie {
        cookies(s, k, text.to_ascii_lowercase().starts_with("set"), cuts);
        return;
    }
    let mut v = value_at(s, k, ends);
    // `Authorization: Bearer X`: the secret is the word after the scheme.
    let scheme = |t: &str| ["bearer", "basic", "token", "bot", "apikey", "digest"].iter().any(|w| t.eq_ignore_ascii_case(w));
    if v.quoted && v.end - v.start > 7 {
        let inner = head(&s[v.start..v.end]);
        if let Some((first, _)) = inner.split_once(' ').filter(|x| scheme(x.0)) {
            v.start += first.len() + 1;
        }
    } else if !v.quoted && scheme(&s[v.start..v.end]) {
        v = value_at(s, skip_blank(b, v.end), ends);
    }
    let value = &s[v.start..v.end];
    let plain_env = sep == 1 && b[j] == b'=' && j == end && k == j + 1 && !text.bytes().any(|c| c.is_ascii_lowercase());
    let how = if v.quoted {
        How::Quoted
    } else if text.starts_with('-') {
        How::Flag
    } else if plain_env {
        How::Env
    } else {
        How::Bare
    };
    // `password: letmeinplease` alone on its line, as in YAML and ini files.
    let word = name == Name::Password && how == How::Bare && is_lone_word(s, a, end, &v);
    let hidden = word
        || match name {
            Name::Header => value.len() >= 8 && !is_variable(value) && !is_placeholder(value) && (value.len() >= 16 || value.bytes().any(|c| c.is_ascii_digit())),
            _ => hides(value, name, how),
        };
    if hidden {
        cuts.push((v.start, v.end));
    }
}

/// A lowercase word that is the whole value of a `name: word` or `name=word`
/// setting: nothing but the name before it on its line, nothing but a comment
/// after it. Code (`password: str,`, `password = username`) does not fit.
fn is_lone_word(s: &str, name_at: usize, name_end: usize, v: &Value) -> bool {
    let value = head(&s[v.start..v.end]);
    let starts = matches!(before(s, name_at, 48).trim(), "" | "-" | "export");
    let between = s[name_end..v.start].trim_start_matches(['"', '\'']);
    let setting = between == "=" || between.starts_with(':');
    let rest = s[v.end..].split('\n').next().unwrap_or("").trim_start();
    starts
        && setting
        && (rest.is_empty() || rest.starts_with('#'))
        && value.len() >= 6
        && value.len() == v.end - v.start
        && value.bytes().all(|c| c.is_ascii_lowercase())
        && !value.contains("pass")
        && !matches!(value, "string" | "varchar" | "boolean" | "number" | "required" | "optional" | "hidden" | "prompt" | "secret" | "changeme" | "example" | "undefined")
}

/// `Cookie: a=…; b=…` (every value) or `Set-Cookie: a=…; Path=/` (the first).
fn cookies(s: &str, mut i: usize, set: bool, cuts: &mut Cuts) {
    let b = s.as_bytes();
    for _ in 0..64 {
        let name = i + b[i..].iter().take(LOOK).take_while(|&&c| is_name_byte(c)).count();
        if name == i || b.get(name) != Some(&b'=') {
            return;
        }
        let a = name + 1;
        // No cookie is longer than this; the bound keeps the pass linear.
        let e = a + b[a..].iter().take(8192).take_while(|&&c| !c.is_ascii_whitespace() && !matches!(c, b';' | b'"' | b'\'')).count();
        let value = &s[a..floor(s, e)];
        if value.len() >= 4 && !is_variable(value) && !is_placeholder(value) {
            cuts.push((a, floor(s, e)));
        }
        if set || b.get(e) != Some(&b';') {
            return;
        }
        i = skip_blank(b, e + 1);
    }
}

// ------------------------------------------------------------------ URLs

fn url_secrets(s: &str, cuts: &mut Cuts) {
    let b = s.as_bytes();
    for (i, _) in s.match_indices("://") {
        let a = i + 3;
        let n = b[a..].iter().take(LOOK * 2).take_while(|&&c| !c.is_ascii_whitespace() && !matches!(c, b'/' | b'"' | b'\'' | b'`' | b'<' | b'>')).count();
        let Some(at) = b[a..a + n].iter().rposition(|&c| c == b'@') else { continue };
        let user = &s[a..a + at];
        match user.split_once(':') {
            Some((name, pass)) => {
                if !pass.is_empty() && !is_variable(pass) && !is_placeholder(pass) {
                    cuts.push((a + name.len() + 1, a + at));
                }
            }
            None => {
                if user.len() >= 16 && user.bytes().any(|c| c.is_ascii_digit()) {
                    cuts.push((a, a + at));
                }
            }
        }
    }
    // Webhook URLs carry their secret as a path segment.
    for (marker, skip) in [("hooks.slack.com/services/", 2), ("/api/webhooks/", 1)] {
        for (i, _) in s.match_indices(marker) {
            let mut a = i + marker.len();
            for _ in 0..skip {
                a += b[a..].iter().take(64).take_while(|c| c.is_ascii_alphanumeric()).count();
                if b.get(a) == Some(&b'/') {
                    a += 1;
                }
            }
            let n = b[a..].iter().take_while(|&&c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_').count();
            if n >= 16 {
                cuts.push((a, a + n));
            }
        }
    }
}

// ------------------------------------------------------------------ command lines

const COMMANDS: [&str; 8] = ["sshpass", "mysql", "mariadb", "machine", "login", "curl", "wget", "sudo -S"];
static COMMAND_STARTS: Starts = Starts::new(&COMMANDS);

/// Password options whose meaning depends on the command on the same line.
fn command_lines(s: &str, cuts: &mut Cuts) {
    let b = s.as_bytes();
    let mut i = 0;
    while i + 1 < b.len() {
        if !(COMMAND_STARTS.at(b[i], b[i + 1]) && COMMANDS.iter().any(|c| b[i..].starts_with(c.as_bytes()))) {
            i += 1;
            continue;
        }
        let at = b[..i].iter().rposition(|&c| c == b'\n').map_or(0, |p| p + 1);
        let end = b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |p| i + p);
        command_line(s, at, s[at..end].trim_end(), cuts);
        // One visit per line.
        i = end + 1;
    }
}

fn command_line(s: &str, at: usize, line: &str, cuts: &mut Cuts) {
    let words: Vec<(usize, &str)> = line.split_ascii_whitespace().map(|w| (at + (w.as_ptr() as usize - line.as_ptr() as usize), w)).collect();
    let has = |names: &[&str]| words.iter().any(|(_, w)| names.contains(&w.trim_matches(['`', '"', '\'', '$', '(']).rsplit('/').next().unwrap_or("")));
    let (sshpass, mysql) = (has(&["sshpass"]), has(&["mysql", "mariadb", "mysqldump", "mariadb-dump", "mysqladmin"]));
    let registry = has(&["login"]) && has(&["docker", "podman", "helm", "oras", "buildah", "skopeo"]);
    let http = has(&["curl", "wget"]);
    let netrc = has(&["machine"]) && has(&["login"]);
    let sudo = line.contains("sudo -S");
    // `bare`: the word could just as well be the next option.
    let mut hide = |a: usize, w: &str, bare: bool| {
        let lead = w.len() - w.trim_start_matches(['"', '\'']).len();
        let v = w[lead..].trim_end_matches(['"', '\'', ';', '`', ')']);
        if !v.is_empty() && !is_variable(v) && !is_placeholder(v) && (!bare || lead > 0 || !is_option(v)) && !v.starts_with('|') {
            cuts.push((a + lead, a + lead + v.len()));
        }
    };
    for (n, &(a, w)) in words.iter().enumerate() {
        let next = words.get(n + 1).copied();
        match w {
            "password" if netrc => next.into_iter().for_each(|(a, w)| hide(a, w, false)),
            "-p" if sshpass || registry => next.into_iter().for_each(|(a, w)| hide(a, w, true)),
            "-u" | "--user" if http => {
                if let Some((a, w)) = next {
                    if let Some((user, pass)) = w.split_once(':') {
                        hide(a + user.len() + 1, pass, false);
                    }
                }
            }
            "echo" | "printf" if sudo => next.into_iter().for_each(|(a, w)| hide(a, w, true)),
            _ => {
                if (mysql || sshpass) && w.len() > 2 && w.starts_with("-p") {
                    hide(a + 2, &s[a + 2..a + w.len()], false);
                }
            }
        }
    }
}

// ------------------------------------------------------------------ token prefixes

/// `(prefix, least length after it, extra characters the body may hold)`.
const PREFIXES: [(&str, usize, &str); 48] = [
    ("sk-", 16, ""),
    ("sk_live_", 16, ""),
    ("sk_test_", 16, ""),
    ("rk_live_", 16, ""),
    ("rk_test_", 16, ""),
    ("whsec_", 24, ""),
    ("ghp_", 13, ""),
    ("gho_", 13, ""),
    ("ghu_", 13, ""),
    ("ghs_", 13, ""),
    ("ghr_", 13, ""),
    ("github_pat_", 20, ""),
    ("glpat-", 13, ""),
    ("xoxb-", 13, ""),
    ("xoxp-", 13, ""),
    ("xoxa-", 13, ""),
    ("xoxr-", 13, ""),
    ("xoxs-", 13, ""),
    ("xapp-", 13, ""),
    ("AKIA", 13, ""),
    ("ASIA", 16, ""),
    ("eyJ", 20, "."),
    ("AIza", 30, ""),
    ("ya29.", 20, "."),
    ("1//0", 30, ""),
    ("GOCSPX-", 20, ""),
    ("npm_", 30, ""),
    ("pypi-AgE", 30, ""),
    ("hf_", 30, ""),
    ("SG.", 40, "."),
    ("key-", 32, ""),
    ("xkeysib-", 32, ""),
    ("dop_v1_", 32, ""),
    ("shpat_", 24, ""),
    ("AGE-SECRET-KEY-1", 40, ""),
    ("hvs.", 20, "."),
    ("tskey-", 20, ""),
    ("gsk_", 20, ""),
    ("xai-", 20, ""),
    ("r8_", 30, ""),
    ("sbp_", 30, ""),
    ("ATATT", 30, "="),
    ("lin_api_", 20, ""),
    ("ntn_", 30, ""),
    ("figd_", 30, ""),
    ("glsa_", 30, ""),
    ("sntrys_", 30, "="),
    ("dckr_pat_", 20, ""),
];

static PREFIX_STARTS: Starts = {
    let mut words = [""; PREFIXES.len()];
    let mut i = 0;
    while i < PREFIXES.len() {
        words[i] = PREFIXES[i].0;
        i += 1;
    }
    Starts::new(&words)
};

fn is_part(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'-' || c == b'_'
}

/// Known token prefixes, also when glued to other text or to a JSON-escaped `\n`.
fn prefixed_tokens(s: &str, cuts: &mut Cuts) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let boundary = i == 0 || !is_part(b[i - 1]) || (i >= 2 && b[i - 2] == b'\\' && matches!(b[i - 1], b'n' | b'r' | b't'));
        if !PREFIX_STARTS.at(b[i], b.get(i + 1).copied().unwrap_or(0)) || !boundary {
            i += 1;
            continue;
        }
        let Some(&(prefix, least, extra)) = PREFIXES.iter().find(|p| b[i..].starts_with(p.0.as_bytes())) else {
            i += 1;
            continue;
        };
        let body = i + prefix.len();
        let slash = prefix == "1//0";
        let n = b[body..].iter().take_while(|&&c| is_part(c) || extra.as_bytes().contains(&c) || (slash && c == b'/')).count();
        let rest = &s[body..body + n];
        let fits = n >= least
            && match prefix {
                // `sk-` alone also starts locale names and slugs.
                "sk-" => rest.bytes().any(|c| c.is_ascii_digit() || c.is_ascii_uppercase()),
                "key-" => n == 32 && rest.bytes().all(|c| c.is_ascii_hexdigit()),
                _ => true,
            };
        if fits {
            cuts.push((i, body + n));
            i = body + n;
        } else {
            i += 1;
        }
    }
}

// ------------------------------------------------------------------ random tokens

/// Identifiers of this shape are public handles, not secrets.
const ID_PREFIXES: [&str; 23] = [
    "toolu_",
    "msg_",
    "req_",
    "call_",
    "ses_",
    "prt_",
    "chatcmpl-",
    "resp_",
    "run_",
    "thread_",
    "file-",
    "srvtoolu_",
    "sha256-",
    "sha512-",
    // Stripe object ids and publishable keys.
    "acct_",
    "cus_",
    "sub_",
    "price_",
    "prod_",
    "evt_",
    "plink_",
    "pk_live_",
    "pk_test_",
];

fn is_token_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'_' | b'-')
}

fn is_uuid(t: &str) -> bool {
    t.len() == 36 && t.bytes().enumerate().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == b'-' } else { c.is_ascii_hexdigit() })
}

/// Long strings that look random enough to be secrets without being named.
fn random_tokens(s: &str, cuts: &mut Cuts) {
    let b = s.as_bytes();
    let mut i = 0;
    // Whether the current whitespace-delimited word is a URL.
    let (mut word_end, mut url) = (0, false);
    while i < b.len() {
        if !is_token_byte(b[i]) {
            i += 1;
            continue;
        }
        let mut a = i;
        while i < b.len() && is_token_byte(b[i]) {
            i += 1;
        }
        // The `n` of a JSON-escaped newline is not part of the token.
        if a > 0 && b[a - 1] == b'\\' && matches!(b[a], b'n' | b'r' | b't') {
            a += 1;
        }
        let mut e = i;
        while e < b.len() && e < i + 2 && b[e] == b'=' {
            e += 1;
        }
        if e - a < 16 {
            continue;
        }
        if a >= word_end {
            let start = a - b[..a].iter().rev().take(LOOK).take_while(|c| !c.is_ascii_whitespace()).count();
            word_end = a + b[a..].iter().position(u8::is_ascii_whitespace).unwrap_or(b.len() - a);
            url = s[floor(s, start)..floor(s, word_end.min(a + LOOK))].contains("://");
        }
        if !url && is_random(s, a, &s[a..i]) {
            cuts.push((a, e));
        }
    }
}

fn is_random(s: &str, a: usize, t: &str) -> bool {
    if ID_PREFIXES.iter().any(|p| t.starts_with(p)) || t.starts_with("sha1-") || t.starts_with("sha384-") || t.starts_with("AAAA") || is_uuid(t) {
        return false;
    }
    let h = head(t);
    let count = |f: fn(&u8) -> bool| h.bytes().filter(f).count();
    let (lower, upper, digit) = (count(u8::is_ascii_lowercase), count(u8::is_ascii_uppercase), count(u8::is_ascii_digit));
    // Hashes and ids: hex needs a name to count as a secret.
    if digit == 0 || lower + upper == 0 || h.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
        return false;
    }
    // `<bot id>:AA…`, a Telegram bot token.
    if t.len() >= 33 && t.starts_with("AA") && s[..a].strip_suffix(':').is_some_and(|x| x.bytes().rev().take_while(u8::is_ascii_digit).count() >= 8) {
        return true;
    }
    // The local part of an address, such as a calendar id.
    if s[a + t.len()..].starts_with('@') {
        return false;
    }
    let lead = before(s, a, 16).trim_end_matches(['"', '\'', ':', '=', ' ', '\\']).to_ascii_lowercase();
    if ["id", "sha256", "h1", "hash", "rev", "digest", "checksum"].iter().any(|w| lead.ends_with(w)) {
        return false;
    }
    if t.contains('/') && t.split('/').any(|x| x.len() >= 3 && x.bytes().all(|c| c.is_ascii_lowercase())) {
        return false;
    }
    let (turns, words) = (turns(t), wordish(t));
    let pieces = || h.split(['-', '_', '+', '/']);
    let mixed = lower > 0 && upper > 0;
    // Both letter cases and a digit, with one long stretch that has both cases:
    // slugs followed by a hash and drawing data in SVG files do not.
    if t.len() >= 32 && mixed && turns >= 0.3 && words <= 0.6 && pieces().any(|p| p.len() >= 12 && p.bytes().any(|c| c.is_ascii_lowercase()) && p.bytes().any(|c| c.is_ascii_uppercase())) {
        return true;
    }
    // One letter case: only unbroken strings, and not Nix's base32 hashes.
    let nix32 = |x: &str| x.bytes().all(|c| c.is_ascii_digit() || b"abcdfghijklmnpqrsvwxyz".contains(&c));
    let store = (matches!(t.len(), 32 | 52) && nix32(t)) || (t.len() > 33 && t.as_bytes()[32] == b'-' && nix32(&t[..32]));
    if !mixed && digit >= 4 && turns >= 0.2 && !store && pieces().any(|p| p.len() >= 32) {
        return true;
    }
    // Shorter strings count when a naming word stands close by.
    let near = before(s, a, 40).to_ascii_lowercase();
    let named = ["token", "secret", "password", "passwd", "api key", "apikey", "api_key", "bearer", "authorization", "credential", "heslo"].iter().any(|k| near.contains(k));
    named && !t.contains('/') && turns >= 0.3 && words <= 0.6 && pieces().any(|p| p.len() >= 12)
}
