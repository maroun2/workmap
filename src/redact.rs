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
    let public = key_blocks(s, &mut cuts);
    named_values(s, &mut cuts);
    rare_words(s, &mut cuts);
    url_secrets(s, &mut cuts);
    command_lines(s, &mut cuts);
    prefixed_tokens(s, &mut cuts);
    crypt_hashes(s, &mut cuts);
    random_tokens(s, &public, &mut cuts);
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
/// END loses the base64 that follows the header. Returns the bodies of
/// certificates and public keys, which look random and are not secret.
fn key_blocks(s: &str, cuts: &mut Cuts) -> Cuts {
    let mut public = Cuts::new();
    let mut from = 0;
    let mut next_end: Option<Option<usize>> = None;
    while let Some(i) = s[from..].find("-----BEGIN ") {
        let start = from + i + "-----BEGIN ".len();
        from = start;
        let label_end = match head(&s[start..]).find("-----") {
            Some(j) => start + j,
            None => continue,
        };
        let label = &s[start..label_end];
        let private = label.contains("PRIVATE KEY");
        if !private && !label.contains("CERTIFICATE") && !label.contains("PUBLIC KEY") {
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
        if !private {
            // No END line: not a block.
            if let Some(e) = end {
                public.push((body, e));
                from = e;
            }
            continue;
        }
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
    public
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
const NOT_A_VALUE: [&str; 40] = [
    "issuer",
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
const NAME_WORDS: [&str; 15] = ["auth", "bearer", "cookie", "credential", "heslo", "kennwort", "key", "pass", "psk", "pwd", "secret", "senha", "sig", "token", "wachtwoord"];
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
        let kind = if matches!(x, "password" | "passwd" | "pwd" | "pass" | "passphrase" | "heslo" | "passwort" | "kennwort" | "wachtwoord" | "senha" | "psk")
            || x.ends_with("password")
            || x.ends_with("passwd")
        {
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
    // `AUTH_TOKEN_KEY` names where a token is kept: only a random value counts.
    if i + 1 < w.len() && w.last().is_some_and(|x| x == "key") {
        return Some(Name::Key);
    }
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
    cookie: (usize, usize),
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
        // Algorithm names, as in `signature=sha256`.
        || matches!(l.as_str(), "sha1" | "sha256" | "sha384" | "sha512" | "md5" | "hmac-sha256" | "hs256" | "rs256" | "es256" | "ed25519" | "bcrypt" | "scrypt" | "argon2" | "argon2id" | "pbkdf2")
        || l.starts_with('<')
        || l.starts_with('[')
        || l.contains("xxxxx")
        || (l.starts_with("your") && ["_", "-", "pass", "token", "secret", "key"].iter().any(|w| l.contains(w)))
        || l.contains("[redacted")
        // `abc...` as written in docs; a long value that ends in dots is not one.
        || (v.len() <= 12 && (l.starts_with("...") || l.ends_with("...") || v.ends_with('…')))
        || l.bytes().all(|c| Some(c) == l.bytes().next())
}

/// Extensions that make a word a file name.
const EXT: [&str; 22] = ["rs", "md", "py", "js", "ts", "json", "toml", "yaml", "yml", "txt", "sh", "go", "env", "nix", "lock", "log", "html", "css", "pdf", "jpg", "png", "db"];

fn has_extension(v: &str) -> bool {
    v.rsplit_once('.').is_some_and(|(a, e)| !a.is_empty() && EXT.contains(&e))
}

fn is_path(v: &str) -> bool {
    let v = head(v);
    if v.starts_with("./") || v.starts_with("../") || v.starts_with("~/") || (v.contains('/') && has_extension(v)) {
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

/// `getpass(`, `os.environ[`, `row[1`: a call or an index, not a literal.
fn is_call(v: &str) -> bool {
    let Some(i) = v.find(['(', '[']) else { return false };
    let f = &v[..i];
    f.bytes().next().is_some_and(|c| c.is_ascii_lowercase() || c == b'_')
        && f.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.'))
        && (f.contains('.') || !f.bytes().any(|c| c.is_ascii_digit()))
}

/// `self.token`, `config.auth_token`: a member of something code calls so.
/// `john.smith` is not one.
fn is_member(v: &str) -> bool {
    const HOLDERS: [&str; 16] = ["self", "this", "config", "cfg", "settings", "env", "args", "opts", "options", "request", "req", "params", "data", "process", "secrets", "ctx"];
    // `Summer.Pass2024` is a password: members have no digits.
    if !is_member_chain(v) || v.bytes().any(|c| c.is_ascii_digit()) {
        return false;
    }
    let l = v.to_ascii_lowercase();
    l.split('.').next().is_some_and(|x| HOLDERS.contains(&x)) || l.rsplit('.').next().is_some_and(|x| ["pass", "token", "secret", "key", "_"].iter().any(|w| x.contains(w)))
}

/// `$Money` or, in single quotes where nothing expands, `$unshine2026x`: a
/// password that starts with `$`, not a variable. Variables are written in
/// capitals or `camelCase`, or are named like a secret.
fn is_dollar_password(v: &str, single_quoted: bool) -> bool {
    let Some(t) = v.strip_prefix('$') else { return false };
    let l = head(t).to_ascii_lowercase();
    t.len() >= 4
        && t.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        && t.bytes().any(|c| c.is_ascii_lowercase())
        && !["pass", "pwd", "token", "secret", "key", "cred", "auth"].iter().any(|w| l.contains(w))
        && !matches!(l.as_str(), "true" | "false" | "null")
        && (single_quoted || (t.starts_with(|c: char| c.is_ascii_uppercase()) && !t.contains('_')))
}

/// `${DB_PASS:-hunter2}`: the text a shell uses when the variable is unset.
fn has_literal_default(v: &str) -> bool {
    let Some(inner) = v.strip_prefix("${") else { return false };
    let name = inner.bytes().take_while(|c| c.is_ascii_alphanumeric() || *c == b'_').count();
    let rest = &inner[name..];
    let Some(d) = rest.strip_prefix(":-").or_else(|| rest.strip_prefix('-')).or_else(|| rest.strip_prefix(":=")) else { return false };
    let d = d.trim_end_matches('}');
    d.len() >= 4 && !d.starts_with('$') && d.bytes().any(|c| c.is_ascii_digit()) && !is_path(d)
}

/// `?? 'x'`, `|| "x"`, `or "x"` further along the line of a secret name.
fn literal_default(s: &str, from: usize, name: Name, cuts: &mut Cuts) {
    let line = s[from..floor(s, from + 120)].split('\n').next().unwrap_or("");
    for op in ["??", "||", " or "] {
        let Some(p) = line.find(op) else { continue };
        let after = line[p + op.len()..].trim_start();
        let Some(q @ ('"' | '\'')) = after.chars().next() else { continue };
        let Some(n) = after[1..].find(q) else { continue };
        let value = &after[1..1 + n];
        if !value.contains(' ') && value.bytes().any(|c| c.is_ascii_digit()) && hides(value, name, How::Quoted) {
            let a = from + (value.as_ptr() as usize - line.as_ptr() as usize);
            cuts.push((a, a + n));
        }
    }
}

/// The variable in `f(password=db_password, …)`: named like a secret, no digit,
/// and code goes on right after it.
fn is_reference(v: &str, next: Option<&u8>) -> bool {
    let l = v.to_ascii_lowercase();
    matches!(next, Some(b',' | b')'))
        && v.bytes().all(|c| c.is_ascii_alphabetic() || c == b'_')
        && (v.contains('_') || (v.starts_with(|c: char| c.is_ascii_lowercase()) && v.bytes().any(|c| c.is_ascii_uppercase())))
        && ["pass", "pwd", "token", "secret", "key"].iter().any(|w| l.contains(w))
}

/// `input_token=2048`: a number of tokens, not a token.
fn is_counter(name: &str, v: &str) -> bool {
    const COUNTS: [&str; 14] = ["input", "output", "total", "prompt", "completion", "cached", "cache", "max", "min", "num", "reasoning", "eos", "bos", "pad"];
    !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()) && words(name).iter().any(|w| COUNTS.contains(&w.as_str()))
}

/// `name=value` written together for a password, token or secret. 0.5.0 hid
/// these as a whole, so only what is plainly no literal stays readable.
fn hides_joined(v: &str, next: Option<&u8>) -> bool {
    let h = head(v);
    let format = h.strip_prefix('{').is_some_and(|t| t.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'{' | b'}'))) || (h.starts_with('%') && h.len() <= 3);
    !v.is_empty() && !is_variable(v) && !is_placeholder(v) && !is_path(v) && !format && !is_call(h) && !is_member(h) && !is_reference(h, next)
}

/// A password may hold `,` `;` `&`: take what follows too, unless it is the
/// next `key=value` pair.
fn joined_end(s: &str, mut end: usize) -> usize {
    let b = s.as_bytes();
    let stop = |c: &u8| c.is_ascii_whitespace() || matches!(c, b'"' | b'\'' | b'`' | b',' | b';' | b'&' | b'<' | b'>' | b'|' | b'\\');
    let limit = end + LOOK;
    while end < limit && matches!(b.get(end), Some(b',' | b';' | b'&' | b'|' | b'<' | b'>' | b'\\')) {
        let a = end + 1;
        let n = b[a..].iter().take(LOOK).take_while(|&c| !stop(c)).count();
        let chunk = &b[a..a + n];
        let escape = b[end] == b'\\' && matches!(chunk.first(), None | Some(b'n' | b'r' | b't'));
        if n == 0 || escape || chunk.contains(&b'=') || (b[end] == b'<' && chunk[0] == b'/') || matches!(chunk.first(), Some(b'$' | b'-' | b'.' | b'/')) {
            break;
        }
        end = a + n;
    }
    end
}

fn hides(v: &str, name: Name, how: How) -> bool {
    let min = match (name, how) {
        (_, How::Prose) => 8,
        (Name::Password, _) => 4,
        _ => 6,
    };
    // `133/134` counts; `null}var` is code.
    let fraction = v.contains('/') && v.bytes().all(|c| c.is_ascii_digit() || c == b'/');
    let code = how == How::Bare && v.split_once(['}', ')', ']']).is_some_and(|(a, _)| !a.is_empty() && is_placeholder(a));
    if v.len() < min || is_variable(v) || is_placeholder(v) || is_path(v) || fraction || code {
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
        // `"Forgot your password?"` is text on a screen, not a password.
        How::Quoted => !h.contains(' ') || (name == Name::Password && v.len() <= 64 && !h.starts_with(' ') && !h.ends_with(['?', '.']) && !h.to_ascii_lowercase().contains("password")),
        How::Bare => {
            // `ourSecret: Uint8Array` declares a type.
            let typed = ["Uint", "Int", "Float", "BigInt", "BigUint"].iter().any(|t| h.starts_with(t)) && h.ends_with("Array");
            let identifier = v.len() < 32 && h.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') && wordish(h) > 0.6 && turns(h) < 0.35;
            !h.contains(['(', '[', '{']) && h.bytes().any(|c| !c.is_ascii_alphabetic() && !matches!(c, b'_' | b'.' | b'-')) && !is_member_chain(h) && !identifier && !typed
        }
        How::Prose => {
            let date = h.len() > 4 && h.as_bytes()[..4].iter().all(u8::is_ascii_digit) && h.as_bytes()[4] == b'-';
            let file = has_extension(h);
            let symbols = h.bytes().any(|c| !c.is_ascii_alphanumeric() && !matches!(c, b'_' | b'.' | b'-'));
            let words = wordish(h);
            // After `password is`, both cases and a digit are enough.
            let typed = three_classes(h) && (name == Name::Password || words <= 0.75);
            digit && h.bytes().any(|c| c.is_ascii_alphabetic()) && !date && !file && !h.contains(['/', ':', '(', '[', '{', '=']) && (symbols || words <= 0.45 || typed)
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
        // `token=="abc"`, written together: a comparison with a literal.
        let lower = text.to_ascii_lowercase();
        if rest[0] == b'=' && j == end && ["password", "token", "secret"].iter().any(|w| lower.ends_with(w)) {
            let v = value_at(s, j + 2, ends);
            let value = head(&s[v.start..v.end]);
            let literal = is_dollar_password(value, v.quoted && b[v.start - 1] == b'\'');
            if (v.quoted || value.bytes().any(|c| c.is_ascii_digit())) && !value.starts_with(' ') && (literal || hides_joined(value, b.get(v.end))) {
                cuts.push((v.start, v.end));
            }
        }
        return;
    } else if matches!(rest.first(), Some(b'=' | b':')) {
        1
    } else {
        0
    };
    if matches!(name, Name::Password | Name::Token) {
        literal_default(s, end, name, cuts);
    }
    if sep == 0 {
        if matches!(name, Name::Password | Name::Token) {
            value_line(s, a, i, cuts);
        }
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
            // `the password for the router is X`, `heslo k routeru je X`.
            let w = k + b[k..].iter().take(8).take_while(|c| c.is_ascii_alphabetic()).count();
            if matches!(&s[k..w], "for" | "on" | "k" | "pro" | "na" | "do" | "od") {
                let near = s[w..floor(s, w + 40)].split('\n').next().unwrap_or("");
                if let Some(p) = [" is ", " je "].iter().find_map(|x| near.find(x)) {
                    k = w + p + 4;
                } else if let Some(p) = near.find(':').filter(|_| text.eq_ignore_ascii_case("heslo")) {
                    // `Heslo na wifi: X`.
                    k = skip_blank(b, w + p + 1);
                }
            }
        }
        let v = value_at(s, k, ends);
        let how = if flag { How::Flag } else { How::Prose };
        if hides(head(&s[v.start..v.end]), name, how) {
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
        cookies(s, k, text.to_ascii_lowercase().starts_with("set"), ends, cuts);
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
    if matches!(name, Name::Password | Name::Token) && block_value(s, a, k, cuts) {
        return;
    }
    // `Some("x")` and its relatives around a literal.
    if !v.quoted
        && matches!(b.get(v.end), Some(b'"'))
        && ["Some(", "String::from(", "SecretString::from(", "SecretString::new(", "Secret::new(", "SecretStr(", "SecretString("].contains(&&s[v.start..v.end])
    {
        v = value_at(s, v.end, ends);
    }
    // A quoted value continued over lines with a backslash.
    if v.quoted && b.get(v.end) == Some(&b'\n') && b[v.end - 1] == b'\\' {
        if let Some(n) = b[v.end + 1..].iter().take(LOOK * 4).position(|&c| c == b[v.start - 1]) {
            v.end += 1 + n;
        }
    }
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
    let lower = text.to_ascii_lowercase();
    let joined = sep == 1 && b[j] == b'=' && j == end && k == j + 1 && !v.quoted && ["password", "token", "secret"].iter().any(|w| lower.ends_with(w));
    // `password="abc"`: the same for a quoted value, which is always a literal.
    // `"password=" + x` is not one.
    let joined_quoted = sep == 1 && b[j] == b'=' && j == end && k == j + 1 && v.quoted && ["password", "token", "secret"].iter().any(|w| lower.ends_with(w));
    // 0.5.0 took such words of more than ten bytes, `/p?token=abc` too.
    let ahead = b[..a].iter().rev().take(11).take_while(|c| !c.is_ascii_whitespace()).count();
    let behind = b[v.end..].iter().take(11).take_while(|c| !c.is_ascii_whitespace()).count();
    let long_word = ahead + (v.end - a) + behind > 10;
    let added = |x: &str| x.starts_with([' ', ',', ')']) || (x.starts_with('+') && (x.ends_with('+') || x.contains([' ', ')'])));
    let cut = v.end;
    if joined || (plain_env && name == Name::Password) {
        v.end = joined_end(s, v.end);
    }
    // The rules look at the start of a value only; the cut covers all of it.
    let value = head(&s[v.start..v.end]);
    let number = value.bytes().all(|c| c.is_ascii_digit());
    // `1st pass: 4096 rows`, `PWD=/Volumes/Data`.
    let other = (text == "pass" && b[j] == b':' && number) || (matches!(text, "PWD" | "OLDPWD") && value.starts_with('/')) || (name == Name::Token && is_counter(text, value));
    let lone = matches!(name, Name::Password | Name::Token) && how == How::Bare && is_lone_value(s, a, end, name, &v);
    // A `;` ends a statement after `this.password=…`, not in a connection string.
    let statement = b.get(cut) == Some(&b';') && text.contains('.') && !(a > 0 && b[a - 1] == b';');
    let next = if statement { Some(&b')') } else { b.get(cut) };
    let hidden = !other
        && (lone
            || (joined && long_word && hides_joined(value, next))
            || (joined_quoted && long_word && !added(value) && hides_joined(value, None))
            || match name {
                Name::Header => value.len() >= 8 && !is_variable(value) && !is_placeholder(value) && (value.len() >= 16 || value.bytes().any(|c| c.is_ascii_digit())),
                _ => hides(value, name, how),
            });
    // `token=self.token` must not be hidden by the looser rules either.
    let code = joined && (is_member(value) || is_call(value) || is_reference(value, next));
    let literal = matches!(name, Name::Password | Name::Token) && (is_dollar_password(value, v.quoted && b[v.start - 1] == b'\'') || has_literal_default(value));
    if literal || (hidden && !code) {
        cuts.push((v.start, v.end));
    }
}

/// A password or token that is the whole value of a `name: value` or
/// `name=value` line: nothing but the name before it, nothing but a comment
/// after it. Code (`password: str,`, `password = username`) does not fit.
fn is_lone_value(s: &str, name_at: usize, name_end: usize, name: Name, v: &Value) -> bool {
    let value = head(&s[v.start..v.end]);
    let prefix = before(s, name_at, 48).trim_start_matches([' ', '\t', '#', '>', '*', '-']).trim_end();
    let between = s[name_end..v.start].trim_start_matches(['"', '\'']);
    let setting = between == "=" || between.starts_with(':');
    let rest = s[v.end..].trim_start_matches([' ', '\t', '\r']);
    const STATE: [&str; 24] = [
        "string",
        "varchar",
        "boolean",
        "number",
        "required",
        "optional",
        "hidden",
        "prompt",
        "secret",
        "changeme",
        "example",
        "undefined",
        "incorrect",
        "disabled",
        "missing",
        "invalid",
        "expired",
        "enabled",
        "rejected",
        "unchanged",
        "changed",
        "updated",
        "correct",
        "removed",
    ];
    if !(matches!(prefix, "" | "export") && setting && (rest.is_empty() || rest.starts_with(['#', '\n'])))
        || value.len() < 6
        || value.len() != v.end - v.start
        || !value.bytes().all(|c| c.is_ascii_alphanumeric())
        || is_placeholder(value)
        // `sharedSecret: Uint8Array` declares a type.
        || ["Array", "Buffer", "String"].iter().any(|t| value.ends_with(t))
    {
        return false;
    }
    let lower = value.bytes().any(|c| c.is_ascii_lowercase());
    let upper = value.bytes().any(|c| c.is_ascii_uppercase());
    if value.bytes().any(|c| c.is_ascii_digit()) {
        // `Welcome123`; `bcrypt2` and `utf8mb4` stay.
        lower && upper
    } else if lower && upper {
        // Letters only and random, not `hashedPassword` or `SecretStr`.
        !is_camel(value) && (turns(value) >= 0.3 || (wordish(value) <= 0.6 && turns(value) >= 0.2))
    } else {
        name == Name::Password && lower && !value.contains("pass") && !STATE.contains(&value)
    }
}

/// `AccessToken`, `csrfToken`: every capital starts a word of three letters or
/// more, as in type and variable names.
fn is_camel(v: &str) -> bool {
    let b = v.as_bytes();
    b.iter().enumerate().all(|(i, c)| !c.is_ascii_uppercase() || b.get(i + 1..i + 3).is_some_and(|next| next.iter().all(u8::is_ascii_lowercase)))
}

/// `password: |` followed by indented lines.
fn block_value(s: &str, name_at: usize, at: usize, cuts: &mut Cuts) -> bool {
    let b = s.as_bytes();
    if !matches!(b.get(at), Some(b'|' | b'>')) {
        return false;
    }
    let chomp = usize::from(matches!(b.get(at + 1), Some(b'-' | b'+')));
    // Only the end of a line starts a block; `| token: |` is a table.
    let mut i = skip_blank(b, at + 1 + chomp);
    if !matches!(b.get(i), None | Some(b'\n' | b'\r')) {
        return false;
    }
    let indent = b[..name_at].iter().rev().take(LOOK).take_while(|&&c| c != b'\n').count();
    for _ in 0..64 {
        let Some(n) = b[i..].iter().position(|&c| c == b'\n') else { break };
        i += n + 1;
        let text = i + b[i..].iter().take(LOOK).take_while(|&&c| c == b' ').count();
        let stop = b[text..].iter().position(|&c| c == b'\n' || c == b'\r').map_or(b.len(), |p| text + p);
        if stop == text {
            continue;
        }
        if text - i <= indent {
            break;
        }
        cuts.push((text, stop));
        i = stop;
    }
    true
}

/// `name: API_TOKEN` followed by `value: X`, as in Kubernetes environments.
fn value_line(s: &str, name_at: usize, name_end: usize, cuts: &mut Cuts) {
    let b = s.as_bytes();
    let key = before(s, name_at, 16).trim_end_matches(['"', '\'', ' ']);
    if !key.strip_suffix(':').is_some_and(|k| k.trim_end_matches(['"', '\'']).ends_with("name")) {
        return;
    }
    let skip = |mut i: usize| {
        i += b[i..].iter().take(32).take_while(|c| c.is_ascii_whitespace() || matches!(c, b'"' | b'\'' | b',')).count();
        i
    };
    let k = skip(name_end);
    if !b[k..].starts_with(b"value") {
        return;
    }
    let mut c = k + 5;
    c += b[c..].iter().take(4).take_while(|c| matches!(c, b'"' | b'\'' | b' ')).count();
    if b.get(c) != Some(&b':') {
        return;
    }
    let mut a = skip_blank(b, c + 1);
    if matches!(b.get(a), Some(b'"' | b'\'')) {
        a += 1;
    }
    let n = b[a..].iter().take(LOOK).take_while(|&&c| !c.is_ascii_whitespace() && !matches!(c, b'"' | b'\'' | b'}')).count();
    let value = &s[a..floor(s, a + n)];
    if value.len() >= 4 && !is_variable(value) && !is_placeholder(value) && !is_path(value) && !value.contains("://") {
        cuts.push((a, a + value.len()));
    }
}

/// Seed phrases, and password words that are not ASCII: one pass for all.
fn rare_words(s: &str, cuts: &mut Cuts) {
    let b = s.as_bytes();
    let mut ends = Ends::default();
    for i in 0..b.len().saturating_sub(1) {
        let word: &[&str] = match (b[i] | 32, b[i + 1] | 32) {
            (b's', b'e') => &["seed"],
            (b'm', b'n') => &["mnemonic"],
            (b'r', b'e') => &["recovery phrase"],
            (b'm', b'o') => &["mot de passe"],
            (b'c', b'o') => &["contraseña", "Contraseña"],
            (b'h', b'a') => &["hasło", "Hasło"],
            // The first byte of a Cyrillic letter, with bit 5 set.
            (0xf0, _) if b[i] == 0xd0 => &["пароль", "Пароль"],
            _ => continue,
        };
        let found = word.iter().find(|w| b[i..].get(..w.len()).is_some_and(|x| x.eq_ignore_ascii_case(w.as_bytes())));
        match found {
            Some(&w) if w.is_ascii() && w != "mot de passe" => seed_phrase(s, i + w.len(), cuts),
            Some(&w) => other_password(s, i + w.len(), &mut ends, cuts),
            None => {}
        }
    }
}

/// `пароль: X`: the word, then `:` or `=`.
fn other_password(s: &str, after: usize, ends: &mut Ends, cuts: &mut Cuts) {
    let b = s.as_bytes();
    let k = skip_blank(b, after);
    if !matches!(b.get(k), Some(b':' | b'=')) {
        return;
    }
    let v = value_at(s, skip_blank(b, k + 1), ends);
    let value = head(&s[v.start..v.end]);
    if value.len() >= 6 && value.bytes().any(|c| !c.is_ascii_alphabetic()) && !is_variable(value) && !is_placeholder(value) && !is_path(value) {
        cuts.push((v.start, v.end));
    }
}

/// Twelve or more short lowercase words after `mnemonic` or `seed`.
fn seed_phrase(s: &str, after: usize, cuts: &mut Cuts) {
    let b = s.as_bytes();
    let gap = |a: usize| a + b[a..].iter().take(8).take_while(|c| matches!(c, b' ' | b'\t' | b':' | b'=' | b'"' | b'\'' | b'\n' | b'_')).count();
    let mut a = gap(after);
    for skip in [&b"phrase"[..], b"words", b"is"] {
        if b[a..].starts_with(skip) {
            a = gap(a + skip.len());
        }
    }
    let (mut at, mut end, mut count) = (a, a, 0);
    while count < 24 {
        let n = b[at..].iter().take(9).take_while(|c| c.is_ascii_lowercase()).count();
        if !(3..=8).contains(&n) {
            break;
        }
        count += 1;
        end = at + n;
        if b.get(end) != Some(&b' ') {
            break;
        }
        at = end + 1;
    }
    if count >= 12 {
        cuts.push((a, end));
    }
}

/// `$6$salt$hash` and its relatives, whole.
fn crypt_hashes(s: &str, cuts: &mut Cuts) {
    let b = s.as_bytes();
    for (i, _) in s.match_indices('$') {
        if !["$1$", "$5$", "$6$", "$y$", "$2a$", "$2b$", "$2y$", "$argon2"].iter().any(|p| b[i..].starts_with(p.as_bytes())) {
            continue;
        }
        let n = b[i..].iter().take(LOOK).take_while(|&&c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'/' | b'$' | b'=' | b',' | b'+' | b'-')).count();
        if n >= 30 {
            cuts.push((i, i + n));
        }
    }
}

/// `Cookie: a=…; b=…` (every value) or `Set-Cookie: a=…; Path=/` (the first).
fn cookies(s: &str, mut i: usize, set: bool, ends: &mut Ends, cuts: &mut Cuts) {
    let b = s.as_bytes();
    for _ in 0..64 {
        let name = i + b[i..].iter().take(LOOK).take_while(|&&c| is_name_byte(c)).count();
        if name == i || b.get(name) != Some(&b'=') {
            return;
        }
        let a = name + 1;
        // No cookie is longer than this; the bound keeps the pass linear.
        let e = if a >= ends.cookie.0 && a < ends.cookie.1 {
            ends.cookie.1
        } else {
            let e = a + b[a..].iter().take(8192).take_while(|&&c| !c.is_ascii_whitespace() && !matches!(c, b';' | b'"' | b'\'')).count();
            ends.cookie = (a, e);
            e
        };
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
        // `/bot<id>:<token>/`, the Telegram API.
        if b[a..].starts_with(b"api.telegram.org/bot") {
            let k = a + "api.telegram.org/bot".len();
            let id = b[k..].iter().take(20).take_while(|c| c.is_ascii_digit()).count();
            if id >= 6 && b.get(k + id) == Some(&b':') {
                let n = b[k + id + 1..].iter().take(LOOK).take_while(|&&c| is_part(c)).count();
                if n >= 30 {
                    cuts.push((k, k + id + 1 + n));
                }
            }
        }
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

const COMMANDS: [&str; 17] = [
    "sshpass",
    "mysql",
    "mariadb",
    "machine",
    "login",
    "curl",
    "wget",
    "sudo -S",
    "redis-cli",
    "htpasswd",
    "IDENTIFIED BY",
    "zip",
    "sqlcmd",
    "mongo",
    "security add-",
    "smbclient",
    "ConvertTo-SecureString",
];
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
    let redis = has(&["redis-cli"]);
    let zip = has(&["zip", "unzip"]);
    let sqlcmd = has(&["sqlcmd"]);
    let mongo = has(&["mongosh", "mongo", "mongodump", "mongorestore"]);
    let keychain = line.contains("security add-generic-password") || line.contains("security add-internet-password");
    let samba = has(&["smbclient"]);
    // `bare`: the word could just as well be the next option.
    let mut hide = |a: usize, w: &str, bare: bool| {
        let lead = w.len() - w.trim_start_matches(['"', '\'']).len();
        let v = w[lead..].trim_end_matches(['"', '\'', ';', '`', ')']);
        if !v.is_empty() && !is_variable(v) && !is_placeholder(v) && (!bare || lead > 0 || !is_option(v)) && !v.starts_with('|') {
            cuts.push((a + lead, a + lead + v.len()));
        }
    };
    // `htpasswd -b file user password`: the last word of the command.
    if let Some(n) = words.iter().position(|(_, w)| w.ends_with("htpasswd")) {
        let args = words[n + 1..].iter().take_while(|(_, w)| !matches!(*w, "|" | "||" | "&&" | ";" | "&" | "2>&1") && !w.starts_with(['>', '<']) && !w.starts_with("2>"));
        if args.clone().any(|(_, w)| w.starts_with('-') && w.contains('b')) {
            // Options come first; after them `[file] user password`.
            if let Some(&(a, w)) = args.skip_while(|(_, w)| w.starts_with('-')).skip(1).last() {
                hide(a, w, false);
            }
        }
    }
    for (n, &(a, w)) in words.iter().enumerate() {
        let next = words.get(n + 1).copied();
        match w {
            "password" if netrc => next.into_iter().for_each(|(a, w)| hide(a, w, false)),
            "-p" if sshpass || registry => next.into_iter().for_each(|(a, w)| hide(a, w, true)),
            "-a" if redis => next.into_iter().for_each(|(a, w)| hide(a, w, false)),
            "-P" if zip || sqlcmd => next.into_iter().for_each(|(a, w)| hide(a, w, true)),
            "-p" if mongo => next.into_iter().for_each(|(a, w)| hide(a, w, true)),
            "-w" if keychain => next.into_iter().for_each(|(a, w)| hide(a, w, true)),
            "-U" if samba => {
                if let Some((a, w)) = next {
                    if let Some((user, pass)) = w.split_once('%') {
                        hide(a + user.len() + 1, pass, false);
                    }
                }
            }
            "ConvertTo-SecureString" => next.into_iter().filter(|x| x.1.starts_with(['\'', '"'])).for_each(|(a, w)| hide(a, w, false)),
            "BY" if n > 0 && words[n - 1].1 == "IDENTIFIED" => next.into_iter().filter(|x| x.1.starts_with(['\'', '"'])).for_each(|(a, w)| hide(a, w, false)),
            "-u" | "--user" if http => {
                if let Some((a, w)) = next {
                    if let Some((user, pass)) = w.split_once(':') {
                        hide(a + user.len() + 1, pass, false);
                    }
                }
            }
            "echo" | "printf" if sudo => next.into_iter().for_each(|(a, w)| hide(a, w, true)),
            _ => {
                // `--user=a:pw`, `-ua:pw`.
                let glued = w.strip_prefix("--user=").or_else(|| w.strip_prefix("-u")).filter(|_| http);
                if let Some((_, pass)) = glued.and_then(|g| g.split_once(':')) {
                    hide(a + w.len() - pass.len(), pass, false);
                }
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
fn random_tokens(s: &str, public: &[(usize, usize)], cuts: &mut Cuts) {
    let b = s.as_bytes();
    let mut i = 0;
    // Whether the current word, bounded by blanks or quotes, is a URL.
    let (mut word_end, mut url) = (0, false);
    let bound = |c: &u8| c.is_ascii_whitespace() || matches!(c, b'"' | b'\'' | b'`' | b'<' | b'>');
    let mut block = 0;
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
        // Three groups of four make the shortest grouped key.
        if e - a < 14 {
            continue;
        }
        if a >= word_end {
            let start = a - b[..a].iter().rev().take(LOOK).take_while(|&c| !bound(c)).count();
            word_end = a + b[a..].iter().position(bound).unwrap_or(b.len() - a);
            url = s[floor(s, start)..floor(s, word_end.min(a + LOOK))].contains("://");
        }
        while block < public.len() && public[block].1 <= a {
            block += 1;
        }
        let certificate = public.get(block).is_some_and(|p| a >= p.0);
        // Pictures written as text, and mangled Rust names.
        let data = s[..a].ends_with("base64,") || ["iVBORw0KGgo", "R0lGOD", "UklGR", "/9j/", "_ZN"].iter().any(|p| s[a..i].starts_with(p));
        if !certificate && !data && (is_group_key(s, a, &s[a..i], url) || (!url && e - a >= 16 && is_random(s, a, &s[a..i]))) {
            cuts.push((a, e));
        }
    }
}

/// `AB12C-DE34F-GH56I`: a key, recovery code or licence typed in groups of 4 to
/// 8, perhaps after a short first one. Words nearby that say so make it certain.
fn is_group_key(s: &str, a: usize, t: &str, url: bool) -> bool {
    let sep = if t.as_bytes().iter().take(16).any(|&c| c == b'-') { '-' } else { '_' };
    if t.len() > LOOK || ID_PREFIXES.iter().any(|p| t.starts_with(p)) {
        return false;
    }
    let mut groups: Vec<&str> = t.split(sep).collect();
    if groups.first().is_some_and(|g| g.len() < 4) {
        groups.remove(0);
    }
    if groups.len() < 3 || !groups.iter().all(|g| (4..=8).contains(&g.len()) && g.bytes().all(|c| c.is_ascii_alphanumeric())) {
        return false;
    }
    let all = || groups.iter().flat_map(|g| g.bytes());
    if !all().any(|c| c.is_ascii_digit()) {
        return false;
    }
    let lead = &s[floor(s, a.saturating_sub(64))..a];
    let mut lines = lead.rsplit('\n');
    let near = format!("{} {}", lines.next().unwrap_or(""), lines.next().unwrap_or("")).to_ascii_lowercase();
    let named = ["recovery", "backup code", "backup key", "licence", "license", "activation", "product key"].iter().any(|k| near.contains(k));
    // Letters of one case (or capitalised) with a vowel read as a word. Where a
    // licence or recovery code is announced, capitals are part of it.
    let word = |g: &&&str| {
        let tail = &g[1..];
        g.bytes().all(|c| c.is_ascii_alphabetic())
            && (tail.bytes().all(|c| c.is_ascii_lowercase()) || (!named && g.bytes().all(|c| c.is_ascii_uppercase())))
            && g.bytes().any(|c| b"aeiouyAEIOUY".contains(&c))
    };
    if groups.iter().filter(word).count() * 3 > groups.len() {
        return false;
    }
    if named {
        return true;
    }
    if url || !all().any(|c| c.is_ascii_alphabetic()) || all().all(|c| c.is_ascii_hexdigit()) {
        return false;
    }
    // A scrambled group goes from letters to digits and back, with no word in it.
    let scrambled = |g: &&&str| {
        let changes = g.as_bytes().windows(2).filter(|w| w[0].is_ascii_digit() != w[1].is_ascii_digit()).count();
        let spoken = g.split(|c: char| !c.is_ascii_lowercase()).any(|r| r.len() >= 4 && r.bytes().any(|c| b"aeiouy".contains(&c)));
        changes >= 2 && !spoken
    };
    let n = groups.iter().filter(scrambled).count();
    let even = groups.len() >= 4 && groups.iter().all(|g| g.len() == groups[0].len());
    n >= 2 || (even && n >= 1)
}

fn is_random(s: &str, a: usize, t: &str) -> bool {
    // A public address, not a key.
    if t.len() == 42 && t.strip_prefix("0x").is_some_and(|x| x.bytes().all(|c| c.is_ascii_hexdigit())) {
        return false;
    }
    if ID_PREFIXES.iter().any(|p| t.starts_with(p)) || t.starts_with("sha1-") || t.starts_with("sha384-") || t.starts_with("AAAA") || is_uuid(t) {
        return false;
    }
    let h = head(t);
    let count = |f: fn(&u8) -> bool| h.bytes().filter(f).count();
    let (lower, upper, digit) = (count(u8::is_ascii_lowercase), count(u8::is_ascii_uppercase), count(u8::is_ascii_digit));
    // Hex of a key's length with a key named just before it, also on the line
    // above, and nothing saying it is a hash.
    if matches!(t.len(), 32 | 40 | 48 | 64) && h.bytes().all(|c| c.is_ascii_hexdigit()) && !s[..a].ends_with('/') {
        let lead = s[floor(s, a.saturating_sub(64))..a].trim_end();
        let mut lines = lead.rsplit('\n');
        let near = format!("{} {}", lines.next().unwrap_or(""), lines.next().unwrap_or("")).to_ascii_lowercase();
        let named = ["secret", "api key", "apikey", "api_key", "api-key", "private key", "signing key"].iter().any(|k| near.contains(k));
        // Whole words: `shared` is not `sha`, `revoked` is not `rev`.
        let hash = near.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| ["commit", "sha", "sha1", "sha256", "sha512", "hash", "digest", "rev", "etag", "md5", "checksum", "id"].contains(&w));
        // Forty digits are also a commit: the name must lead straight to them.
        let direct = t.len() != 40 || lead.ends_with([':', '=']) || lead.ends_with(" is");
        if named && !hash && direct {
            return true;
        }
    }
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
    // The word before, as a whole word: `sessionId` and `tool_id` are ids,
    // `android` is not.
    let lead = before(s, a, 24).trim_end_matches(['"', '\'', ':', '=', ' ', '\\']);
    let last = lead.rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-').next().unwrap_or("");
    if words(last).pop().is_some_and(|w| ["id", "ids", "uuid", "guid", "sha", "sha1", "sha256", "h1", "hash", "rev", "digest", "checksum", "etag", "commit"].contains(&w.as_str())) {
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
