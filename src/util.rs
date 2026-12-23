//! Small helpers: stable ids, time formatting, bounded line reading, redaction.

use std::io::{BufRead, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// FNV-1a 64-bit. Deterministic across runs and platforms (unlike std's hasher).
pub fn fnv64(data: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in data.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Stable node id: `<prefix>-<12 hex>` derived only from kind + canonical key.
pub fn stable_id(prefix: &str, key: &str) -> String {
    format!("{}-{:012x}", prefix, fnv64(&format!("{prefix}\0{key}")) & 0xffff_ffff_ffff)
}

pub fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn mtime_unix(meta: &std::fs::Metadata) -> i64 {
    meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Days since 1970-01-01 -> (y, m, d). Howard Hinnant's civil_from_days.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = (if z >= 0 { z } else { z - 146096 }) / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let mp = (if m > 2 { m - 3 } else { m + 9 }) as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Unix seconds -> `YYYY-MM-DD HH:MM` (UTC).
pub fn fmt_ts(ts: i64) -> String {
    if ts <= 0 {
        return "unknown-date".into();
    }
    let (y, m, d) = civil(ts.div_euclid(86400));
    let s = ts.rem_euclid(86400);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}Z", s / 3600, (s % 3600) / 60)
}

pub fn fmt_date(ts: i64) -> String {
    if ts <= 0 {
        return "unknown-date".into();
    }
    let (y, m, d) = civil(ts.div_euclid(86400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// Parse RFC3339-ish `2026-10-10T20:06:47.123Z` / `+02:00` into unix seconds.
pub fn parse_iso(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |a: usize, l: usize| s.get(a..a + l)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (num(0, 4)?, num(5, 2)?, num(8, 2)?, num(11, 2)?, num(14, 2)?, num(17, 2)?);
    let mut t = days_from_civil(y, mo as u32, d as u32) * 86400 + h * 3600 + mi * 60 + se;
    let rest = &s[19..];
    let rest = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if rest.len() >= 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        // Checked slices: transcript text is untrusted and may hold multi-byte chars here.
        let oh: i64 = rest.get(1..3)?.parse().ok()?;
        let om: i64 = rest.get(4..6)?.parse().ok()?;
        let off = oh * 3600 + om * 60;
        t -= if rest.starts_with('+') { off } else { -off };
    }
    Some(t)
}

/// Lexically normalise `a/./b/../c` without touching the filesystem.
pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolve `p` against `base` when relative, then normalise.
pub fn resolve_against(base: &Path, p: &str) -> PathBuf {
    let pp = Path::new(p);
    if pp.is_absolute() {
        normalize(pp)
    } else {
        normalize(&base.join(pp))
    }
}

/// Truncate on a char boundary, collapse whitespace, append an ellipsis.
pub fn clip(s: &str, max: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut out: String = flat.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Split text into at most `max_chunks` pieces of about `max` chars, breaking
/// at whitespace. Whitespace inside each piece is collapsed.
pub fn chunks(text: &str, max: usize, max_chunks: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut n = 0usize;
    for w in text.split_whitespace() {
        let wl = w.chars().count();
        if n > 0 && n + 1 + wl > max {
            out.push(std::mem::take(&mut cur));
            n = 0;
            if out.len() >= max_chunks {
                return out;
            }
        }
        if n > 0 {
            cur.push(' ');
            n += 1;
        }
        let piece: String = w.chars().take(max).collect();
        n += piece.chars().count();
        cur.push_str(&piece);
    }
    if !cur.is_empty() && out.len() < max_chunks {
        out.push(cur);
    }
    out
}

const SECRET_PREFIXES: [&str; 11] = ["sk-", "ghp_", "gho_", "ghs_", "github_pat_", "xoxb-", "xoxp-", "AKIA", "eyJ", "glpat-", "AIza"];

fn has_secret_prefix(token: &str) -> bool {
    SECRET_PREFIXES.iter().any(|p| token.starts_with(p) && token.len() > p.len() + 12)
}

/// Redact prefixed tokens glued to other text: `{"token":"ghp_…"}`, `key=sk-…`,
/// URL userinfo, or a JSON-escaped `\n` in front of the token.
fn redact_embedded(word: &str) -> String {
    let part = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let mut out = String::with_capacity(word.len());
    let mut rest = word;
    while let Some(start) = rest.find(part) {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let (mut token, tail) = rest.split_at(rest.find(|c: char| !part(c)).unwrap_or(rest.len()));
        if out.ends_with('\\') && token.starts_with(['n', 'r', 't']) {
            out.push_str(&token[..1]);
            token = &token[1..];
        }
        out.push_str(if has_secret_prefix(token) { "[redacted]" } else { token });
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// Replace secret-looking tokens before anything is stored or printed.
pub fn redact(s: &str) -> String {
    let mut out = Vec::new();
    // Each piece keeps its trailing whitespace, so layout survives redaction.
    for word in s.split_inclusive(char::is_whitespace) {
        let core = word.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
        let lower = core.to_ascii_lowercase();
        let secretish = has_secret_prefix(core)
            || (core.len() >= 32
                && core.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                && core.chars().any(|c| c.is_ascii_digit())
                && core.chars().any(|c| c.is_ascii_alphabetic()))
            || ((lower.contains("password=") || lower.contains("token=") || lower.contains("secret=")) && core.len() > 10);
        if secretish {
            out.push(word.replace(core, "[redacted]"));
        } else {
            out.push(redact_embedded(word));
        }
    }
    out.concat()
}

/// Result of a bounded line read.
pub enum Line {
    Data(Vec<u8>),
    /// Line exceeded the cap; the remainder was consumed and discarded.
    TooLong(usize),
    Eof,
}

/// Read one `\n` terminated line, never buffering more than `cap` bytes.
pub fn read_line_bounded<R: BufRead>(r: &mut R, buf: &mut Vec<u8>, cap: usize) -> std::io::Result<Line> {
    buf.clear();
    let mut total = 0usize;
    let mut overflow = false;
    loop {
        let avail = r.fill_buf()?;
        if avail.is_empty() {
            if total == 0 {
                return Ok(Line::Eof);
            }
            break;
        }
        let (chunk, done) = match avail.iter().position(|b| *b == b'\n') {
            Some(i) => (&avail[..i], Some(i + 1)),
            None => (avail, None),
        };
        total += chunk.len();
        if !overflow {
            if buf.len() + chunk.len() > cap {
                overflow = true;
                buf.clear();
            } else {
                buf.extend_from_slice(chunk);
            }
        }
        let consumed = done.unwrap_or(avail.len());
        r.consume(consumed);
        if done.is_some() {
            break;
        }
    }
    Ok(if overflow { Line::TooLong(total) } else { Line::Data(std::mem::take(buf)) })
}

/// Read at most `cap` bytes from the start of a file.
pub fn read_head(path: &Path, cap: usize) -> std::io::Result<Vec<u8>> {
    let f = std::fs::File::open(path)?;
    let mut v = Vec::new();
    f.take(cap as u64).read_to_end(&mut v)?;
    Ok(v)
}

/// How long a pipe may stay open after its process has ended; only a surviving
/// grandchild that inherited it takes this long.
const PIPE_GRACE: Duration = Duration::from_secs(2);

/// A child's pipe being drained (up to a cap) on a thread.
struct Drain {
    buf: Arc<Mutex<Vec<u8>>>,
    eof: Receiver<()>,
}

impl Drain {
    fn new(pipe: impl Read + Send + 'static, cap: u64) -> Drain {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let (tx, eof) = mpsc::channel();
        let shared = Arc::clone(&buf);
        std::thread::spawn(move || {
            let mut pipe = pipe.take(cap);
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => shared.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = tx.send(());
        });
        Drain { buf, eof }
    }

    /// Output of an exited process. Waits at most [`PIPE_GRACE`] for EOF.
    fn finish(self) -> Vec<u8> {
        let _ = self.eof.recv_timeout(PIPE_GRACE);
        std::mem::take(&mut *self.buf.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Pids of every process below `root`, read from `/proc` (empty elsewhere).
fn descendants(root: u32) -> Vec<String> {
    let parents: Vec<(u32, u32)> = std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let pid: u32 = e.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(e.path().join("stat")).ok()?;
            // `pid (name) state ppid ...`; the name may contain spaces and ')'.
            let ppid = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()?;
            Some((pid, ppid))
        })
        .collect();
    let mut tree = vec![root];
    let mut i = 0;
    while i < tree.len() {
        let next: Vec<u32> = parents.iter().filter(|(_, pp)| *pp == tree[i]).map(|(p, _)| *p).collect();
        tree.extend(next);
        i += 1;
    }
    tree[1..].iter().map(u32::to_string).collect()
}

/// Kill a child and what it spawned (`git clone` leaves its transport and
/// `index-pack` writing otherwise). Not a process group: Ctrl-C must still
/// reach these commands.
fn kill_tree(child: &mut Child) {
    // List them while the parent links exist, then stop the child first: a shell
    // would otherwise run its next command once its children die.
    let below = descendants(child.id());
    let _ = child.kill();
    if !below.is_empty() {
        let _ = Command::new("/bin/sh").args(["-c", "kill -s KILL \"$@\"", "sh"]).args(&below).stderr(Stdio::null()).status();
    }
    let _ = child.wait();
}

/// Run a command with a wall-clock timeout; returns stdout on success.
pub fn run_cmd(cmd: &mut Command, timeout: Duration) -> Option<String> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let reader = Drain::new(child.stdout.take()?, 32 << 20);
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                let out = reader.finish();
                return if st.success() { Some(String::from_utf8_lossy(&out).into_owned()) } else { None };
            }
            Ok(None) if start.elapsed() > timeout => {
                kill_tree(&mut child);
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => return None,
        }
    }
}

/// Run bounded help probes while preserving output written to either stream.
/// Both streams are capped and drained concurrently; the child is killed at
/// timeout, like `run_cmd`.
pub fn run_cmd_both(cmd: &mut Command, timeout: Duration) -> Option<String> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().ok()?;
    let out_reader = Drain::new(child.stdout.take()?, 32 << 20);
    let err_reader = Drain::new(child.stderr.take()?, 32 << 20);
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                let mut out = out_reader.finish();
                out.extend(err_reader.finish());
                return if st.success() { Some(String::from_utf8_lossy(&out).into_owned()) } else { None };
            }
            Ok(None) if start.elapsed() > timeout => {
                kill_tree(&mut child);
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => return None,
        }
    }
}

/// Like [`run_cmd`] but reports why it failed with a fixed message (never the
/// command's stderr, which may echo credentials).
pub fn run_status(cmd: &mut Command, timeout: Duration) -> Result<String, String> {
    run_bounded(cmd, timeout, None)
}

/// Total bytes of regular files under `dir` (no symlinks followed).
pub fn dir_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(t) if t.is_file() => total += e.metadata().map(|m| m.len()).unwrap_or(0),
                _ => {}
            }
        }
    }
    total
}

/// [`run_status`] that also kills the command when `watch.0` grows beyond `watch.1` bytes.
pub fn run_bounded(cmd: &mut Command, timeout: Duration, watch: Option<(&Path, u64)>) -> Result<String, String> {
    let mut last_check = Instant::now();
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "not installed".to_string()
        } else {
            "could not start".to_string()
        }
    })?;
    let reader = Drain::new(child.stdout.take().ok_or("no stdout")?, 64 << 20);
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                let out = reader.finish();
                return if st.success() { Ok(String::from_utf8_lossy(&out).into_owned()) } else { Err(format!("exit code {}", st.code().map(|c| c.to_string()).unwrap_or_else(|| "signal".into()))) };
            }
            Ok(None) if start.elapsed() > timeout => {
                kill_tree(&mut child);
                return Err(format!("timed out after {}s", timeout.as_secs()));
            }
            Ok(None) => {
                if let Some((dir, max)) = watch {
                    if last_check.elapsed() > Duration::from_millis(250) {
                        last_check = Instant::now();
                        if dir_bytes(dir) > max {
                            kill_tree(&mut child);
                            return Err(format!("exceeded the size cap of {} KiB", max / 1024));
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(_) => return Err("wait failed".into()),
        }
    }
}

/// POSIX shell quoting: bare when safe, otherwise single-quoted.
pub fn sh_quote(s: &str) -> String {
    // `~` is literal except at the start of a word (tilde expansion).
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_=./:,+@#%~".contains(c)) && !s.starts_with('#') && !s.starts_with('~') {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// GitHub-style heading anchor: lowercase, spaces to '-', punctuation dropped.
pub fn slug(heading: &str) -> String {
    heading
        .trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                Some(c)
            } else if c == ' ' {
                Some('-')
            } else {
                None
            }
        })
        .collect()
}

/// Claude Code's project directory name for a cwd (every non-alphanumeric -> '-').
pub fn claude_project_dir_name(path: &str) -> String {
    path.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// `(host, path segments)` of a Git remote or web URL: https, ssh://, git://,
/// git+https, and scp-like `git@host:ns/repo.git`. Credentials, ports, `www.`
/// and a trailing `.git` are dropped; host and segments are lowercased.
pub fn url_parts(url: &str) -> Option<(String, Vec<String>)> {
    let u = url.trim().trim_end_matches(['/', ')', '.', ',', '>', '"', '\'', '`']);
    let u = u.strip_prefix("git+").unwrap_or(u);
    let (host_part, path) = if let Some((scheme, rest)) = u.split_once("://") {
        if !matches!(scheme, "http" | "https" | "ssh" | "git") {
            return None;
        }
        let rest = rest.rsplit_once('@').filter(|(a, _)| !a.contains('/')).map(|x| x.1).unwrap_or(rest);
        let (h, p) = rest.split_once('/')?;
        (h.to_string(), p.to_string())
    } else {
        // scp-like: [user@]host:path (no scheme, colon before any slash)
        let (left, path) = u.split_once(':')?;
        if left.contains('/') || path.starts_with("//") || !left.contains('.') {
            return None;
        }
        (left.rsplit_once('@').map(|x| x.1).unwrap_or(left).to_string(), path.to_string())
    };
    let host = host_part.split(':').next()?.trim_start_matches("www.").to_lowercase();
    if host.is_empty() || !host.contains('.') {
        return None;
    }
    let path = path.split(['?', '#']).next().unwrap_or("");
    let segs: Vec<String> = path.split('/').filter(|s| !s.is_empty()).map(|s| s.trim_end_matches(".git").to_lowercase()).collect();
    if segs.len() < 2 {
        return None;
    }
    Some((host, segs))
}

/// Normalized `host/namespace/repo` of a Git remote URL (all path segments).
pub fn remote_identity(url: &str) -> Option<String> {
    let (h, s) = url_parts(url)?;
    Some(format!("{h}/{}", s.join("/")))
}

/// Possible repository identities inside a web URL (`…/ns/repo/tree/main/x`),
/// longest first; GitLab's `/-/` separator ends the repository path.
pub fn identity_candidates(url: &str) -> Vec<String> {
    let Some((h, segs)) = url_parts(url) else { return vec![] };
    let end = segs.iter().position(|s| s == "-").unwrap_or(segs.len()).min(8);
    (2..=end).rev().map(|n| format!("{h}/{}", segs[..n].join("/"))).collect()
}

/// Git executable: `WORKMAP_GIT_BIN` (written into the systemd unit by
/// `install`, whose manager PATH may not contain git) or `git` from PATH.
pub fn git_bin() -> PathBuf {
    std::env::var_os("WORKMAP_GIT_BIN").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("git"))
}

pub fn git_cmd() -> Command {
    Command::new(git_bin())
}

/// First executable `name` in `path` (a PATH-style list), not canonicalized:
/// profile dirs such as `/run/current-system/sw/bin` survive package updates.
pub fn find_on_path(name: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path?).filter(|d| d.is_absolute()).map(|d| d.join(name)).find(|p| std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false))
}

/// `Ok(version line)` when `bin --version` runs, else why not.
pub fn check_git(bin: &Path) -> Result<String, String> {
    let path = std::env::var("PATH").unwrap_or_default();
    match run_cmd(Command::new(bin).arg("--version"), Duration::from_secs(10)) {
        Some(v) if v.starts_with("git version") => Ok(v.trim().to_string()),
        _ => Err(format!("git is required but `{} --version` did not run (PATH={path}); install git or set WORKMAP_GIT_BIN to its absolute path", bin.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_identities_normalize_every_url_form() {
        let want = Some("github.com/acme/tool".to_string());
        for u in [
            "https://github.com/Acme/tool.git",
            "https://user:secret@github.com/acme/tool",
            "git@github.com:acme/tool.git",
            "ssh://git@github.com:22/acme/tool.git",
            "git+https://github.com/acme/tool.git",
            "https://www.github.com/acme/tool/",
        ] {
            assert_eq!(remote_identity(u), want, "{u}");
        }
        assert_eq!(remote_identity("git@gitlab.example.org:group/sub/proj.git").as_deref(), Some("gitlab.example.org/group/sub/proj"));
        assert_eq!(identity_candidates("https://gitlab.com/g/sub/p/-/blob/main/x.md"), vec!["gitlab.com/g/sub/p", "gitlab.com/g/sub"]);
        assert_eq!(identity_candidates("https://github.com/acme/tool/tree/main/src")[3], "github.com/acme/tool");
        assert_eq!(remote_identity("../sibling.git"), None);
        assert_eq!(remote_identity("C:/x/y"), None);
        assert_eq!(remote_identity("/abs/path"), None);
    }

    #[test]
    fn ids_are_stable_and_prefixed() {
        assert_eq!(stable_id("file", "/a/b"), stable_id("file", "/a/b"));
        assert_ne!(stable_id("file", "/a/b"), stable_id("file", "/a/c"));
        assert!(stable_id("repo", "x").starts_with("repo-"));
    }

    #[test]
    fn iso_roundtrip() {
        let t = parse_iso("2026-10-10T20:06:47.155Z").unwrap();
        assert_eq!(fmt_ts(t), "2026-10-10 20:06Z");
        assert_eq!(parse_iso("2026-10-10T22:06:47+02:00"), Some(t));
        assert_eq!(parse_iso("2026-10-10T18:06:47-02:00"), Some(t));
        for bad in ["2026-10-10T20:06:47+0é:00", "2026-10-10T20:06:47+02:é0", "2026-10-10T20:06é", "2026-10-10T20:06:4é", "short"] {
            assert_eq!(parse_iso(bad), None, "{bad}");
        }
    }

    #[test]
    fn bounded_lines() {
        let data = b"short\nthis-line-is-way-too-long\nok";
        let mut r = std::io::BufReader::with_capacity(4, &data[..]);
        let mut b = Vec::new();
        assert!(matches!(read_line_bounded(&mut r, &mut b, 10).unwrap(), Line::Data(d) if d == b"short"));
        assert!(matches!(read_line_bounded(&mut r, &mut b, 10).unwrap(), Line::TooLong(25)));
        assert!(matches!(read_line_bounded(&mut r, &mut b, 10).unwrap(), Line::Data(d) if d == b"ok"));
        assert!(matches!(read_line_bounded(&mut r, &mut b, 10).unwrap(), Line::Eof));
    }

    #[test]
    fn redacts_tokens() {
        let s = redact("use ghp_abcdefghijklmnopqrstuvwxyz0123 now");
        assert!(s.contains("[redacted]") && !s.contains("ghp_abc"));
        assert_eq!(redact("plain words only"), "plain words only");
    }

    #[test]
    fn redacts_tokens_next_to_newlines_and_tabs() {
        for sep in ["\n", "\t", "\r\n"] {
            let s = redact(&format!("notes:{sep}ghp_abcdefghijklmnopqrstuvwxyz0123{sep}done"));
            assert_eq!(s, format!("notes:{sep}[redacted]{sep}done"), "separator {sep:?}");
        }
    }

    #[test]
    fn redacts_prefixed_tokens_glued_to_other_text() {
        let t = "ghp_abcdefghijklmnopqrstuvwxyz0123";
        for (before, after) in [("{\"token\":\"", "\"}"), ("API_KEY=", ""), ("key=", "&page=2"), ("https://user:", "@example.invalid/x"), ("a\\n", "\\nb"), ("x\u{200b}", "")] {
            assert_eq!(redact(&format!("{before}{t}{after}")), format!("{before}[redacted]{after}"));
        }
        for plain in ["task-completion-notices", "docs/sk-SK/index.md", "see:ghp_short", "C:\\new\\table", "žluťoučký kůň\n"] {
            assert_eq!(redact(plain), plain);
        }
    }

    fn sh(script: &str) -> Command {
        let mut c = Command::new("sh");
        c.args(["-c", script]);
        c
    }

    /// A background grandchild inherits the pipe; the call must not wait for it.
    #[test]
    fn lingering_grandchild_does_not_block_a_finished_command() {
        let (t, long) = (Instant::now(), Duration::from_secs(30));
        assert_eq!(run_cmd(&mut sh("echo hi; sleep 20 &"), long).as_deref(), Some("hi\n"));
        assert_eq!(run_cmd_both(&mut sh("echo hi; sleep 20 &"), long).as_deref(), Some("hi\n"));
        assert_eq!(run_status(&mut sh("echo hi; sleep 20 &"), long).as_deref(), Ok("hi\n"));
        assert!(t.elapsed() < Duration::from_secs(15), "took {:?}", t.elapsed());
    }

    #[test]
    fn timeout_holds_when_a_grandchild_keeps_the_pipe_open() {
        let (t, short) = (Instant::now(), Duration::from_millis(200));
        assert_eq!(run_cmd_both(&mut sh("sleep 20 & sleep 20"), short), None);
        assert!(t.elapsed() < Duration::from_secs(10), "took {:?}", t.elapsed());
    }

    /// Killing the grandchild first would let the shell reach its next command.
    #[cfg(target_os = "linux")]
    #[test]
    fn timed_out_command_does_not_carry_on() {
        let marker = std::env::temp_dir().join(format!("workmap-carry-on-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let script = format!("sleep 20; : > {}", sh_quote(&marker.to_string_lossy()));
        for _ in 0..20 {
            assert!(run_status(&mut sh(&script), Duration::from_millis(100)).is_err());
            assert!(!marker.exists(), "command ran on after the timeout");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn timeout_kills_grandchildren() {
        let marker = std::env::temp_dir().join(format!("workmap-grandchild-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let script = format!("(sleep 1; : > {}) & sleep 20", sh_quote(&marker.to_string_lossy()));
        assert!(run_status(&mut sh(&script), Duration::from_millis(300)).is_err());
        std::thread::sleep(Duration::from_secs(2));
        assert!(!marker.exists(), "grandchild survived the timeout");
    }
}
