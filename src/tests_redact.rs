//! What `redact` hides and what it leaves alone, measured on a made-up corpus.
//!
//! No secret here is real, and none is written out: `{kind:len}` is filled by a
//! seeded generator at run time, so the source holds no token-shaped literal.
//! `cargo test redact_report -- --ignored --nocapture` prints the rates of the
//! current rules next to those of 0.5.0.

use crate::util::redact;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// `len` characters of `set`; with `mixed`, at least one of each class.
    fn text(&mut self, set: &[u8], len: usize, mixed: &[fn(&u8) -> bool]) -> String {
        loop {
            let s: Vec<u8> = (0..len).map(|_| set[(self.next() % set.len() as u64) as usize]).collect();
            if len < 8 || mixed.iter().all(|f| s.iter().any(f)) {
                return String::from_utf8(s).unwrap();
            }
        }
    }

    fn fill(&mut self, kind: &str, len: usize) -> String {
        const LO: &str = "abcdefghijklmnopqrstuvwxyz";
        const UP: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        const DI: &str = "0123456789";
        let lo: fn(&u8) -> bool = u8::is_ascii_lowercase;
        let up: fn(&u8) -> bool = u8::is_ascii_uppercase;
        let di: fn(&u8) -> bool = u8::is_ascii_digit;
        let an = format!("{LO}{UP}{DI}");
        match kind {
            "b62" => self.text(an.as_bytes(), len, &[lo, up, di]),
            "b64" => self.text(format!("{an}+/").as_bytes(), len, &[lo, up, di]),
            "url" => self.text(format!("{an}-_").as_bytes(), len, &[lo, up, di]),
            // Typed passwords: letters, digits and punctuation.
            "pw" => self.text(format!("{an}!@#$%^*_-+.?").as_bytes(), len, &[lo, up, di]),
            // Passwords that survive inside a URL or a connection string.
            "upw" => self.text(format!("{an}!_-.*~").as_bytes(), len, &[lo, up, di]),
            "hex" => self.text(b"0123456789abcdef", len, &[di]),
            "low" => self.text(format!("{LO}{DI}").as_bytes(), len, &[lo, di]),
            "cap" => self.text(format!("{UP}{DI}").as_bytes(), len, &[up, di]),
            "num" => self.text(DI.as_bytes(), len, &[]),
            "word" => self.text(LO.as_bytes(), len, &[]),
            "nix" => self.text(b"0123456789abcdfghijklmnpqrsvwxyz", len, &[di]),
            "uuid" => [8, 4, 4, 4, 12].map(|n| self.text(b"0123456789abcdef", n, &[])).join("-"),
            // Letters of both cases, no digit.
            "alpha" => self.text(format!("{LO}{UP}").as_bytes(), len, &[lo, up]),
            // Typed the way people do: `Xqzvkr…42`.
            "human" => {
                let cap = self.text(UP.as_bytes(), 1, &[]);
                cap + &self.text(LO.as_bytes(), len - 3, &[]) + &self.text(DI.as_bytes(), 2, &[])
            }
            _ => panic!("unknown kind {kind}"),
        }
    }

    /// Expand every `{kind:len}`; returns the text and the generated values.
    /// A kind starting with `=` is generated but is not a secret.
    fn expand(&mut self, template: &str) -> (String, Vec<String>) {
        let (mut out, mut secrets, mut rest) = (String::new(), Vec::new(), template);
        while let Some(i) = rest.find('{') {
            out.push_str(&rest[..i]);
            rest = &rest[i..];
            let spec = rest.find('}').and_then(|j| {
                let (kind, len) = rest[1..j].split_once(':')?;
                let (public, kind) = kind.strip_prefix('=').map(|k| (true, k)).unwrap_or((false, kind));
                let known = ["b62", "b64", "url", "pw", "upw", "hex", "low", "nix", "cap", "num", "word", "uuid", "alpha", "human"].contains(&kind);
                (known).then(|| (j, public, kind.to_string(), len.parse::<usize>().ok()))
            });
            match spec {
                Some((j, public, kind, Some(len))) => {
                    let v = self.fill(&kind, len);
                    out.push_str(&v);
                    if !public {
                        secrets.push(v);
                    }
                    rest = &rest[j + 1..];
                }
                _ => {
                    out.push('{');
                    rest = &rest[1..];
                }
            }
        }
        out.push_str(rest);
        (out, secrets)
    }
}

/// Processor time of this thread where the system tells (Linux), else the
/// clock: a busy machine must not decide the timing tests.
fn busy() -> std::time::Duration {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let start = *START.get_or_init(std::time::Instant::now);
    let ran = std::fs::read_to_string("/proc/thread-self/schedstat").ok().and_then(|t| t.split(' ').next()?.parse().ok());
    ran.map_or_else(|| start.elapsed(), std::time::Duration::from_nanos)
}

/// A secret leaks when any six of its characters in a row survive.
fn leaks(out: &str, secret: &str) -> bool {
    let c: Vec<char> = secret.chars().collect();
    c.windows(6.min(c.len())).any(|w| out.contains(&w.iter().collect::<String>()))
}

const SECRETS: &[(&str, &str)] = &[
    ("github classic", "use ghp_{b62:36} now"),
    ("github fine grained", "github_pat_{b62:22}_{b62:59}"),
    ("github oauth", "gho_{b62:36}"),
    ("gitlab", "glpat-{url:20}"),
    ("openai", "sk-{b62:48}"),
    ("openai project", "sk-proj-{url:74}"),
    ("anthropic", "sk-ant-api03-{url:80}"),
    ("stripe live", "sk_live_{b62:24}"),
    ("stripe restricted", "rk_test_{b62:24}"),
    ("stripe webhook", "signing with whsec_{b62:32} here"),
    ("aws access key id", "id AKIA{cap:16} is the one"),
    ("aws session key id", "ASIA{cap:16}"),
    ("aws secret env", "AWS_SECRET_ACCESS_KEY={b64:40}"),
    ("aws credentials file", "aws_secret_access_key = {b64:40}"),
    ("google api key", "AIza{url:35}"),
    ("google access token", "ya29.{url:80}"),
    ("google refresh token", "1//0{url:60}"),
    ("google client secret", "GOCSPX-{url:28}"),
    ("slack bot", "xoxb-{num:12}-{num:12}-{b62:24}"),
    ("slack webhook", "https://hooks.slack.com/services/T{=cap:8}/B{=cap:8}/{b62:24}"),
    ("discord webhook", "https://discord.com/api/webhooks/{=num:18}/{url:68}"),
    ("telegram bot", "bot {=num:10}:AA{url:33}"),
    ("npm", "npm_{b62:36}"),
    ("pypi", "pypi-AgEIcHlwaS5vcmc{url:80}"),
    ("huggingface", "hf_{b62:34}"),
    ("sendgrid", "SG.{url:22}.{url:43}"),
    ("mailgun", "key-{hex:32}"),
    ("brevo", "xkeysib-{hex:64}-{b62:16}"),
    ("digitalocean", "dop_v1_{hex:64}"),
    ("shopify", "shpat_{hex:32}"),
    ("jwt", "eyJ{url:30}.eyJ{url:60}.{url:43}"),
    ("age key", "AGE-SECRET-KEY-1{cap:58}"),
    ("vault", "hvs.{b62:24}"),
    ("tailscale", "tskey-auth-{b62:12}-{b62:32}"),
    ("groq", "gsk_{b62:52}"),
    ("atlassian", "ATATT3x{url:120}"),
    ("linear", "lin_api_{b62:40}"),
    ("env password", "PASSWORD={pw:12}"),
    ("env quoted password", "DB_PASSWORD=\"{pw:16}\""),
    ("env api key hex", "API_KEY={hex:32}"),
    ("env secret key base", "SECRET_KEY_BASE={hex:64}"),
    ("env export single quoted", "export MY_TOKEN='{low:24}'"),
    ("env smtp pass", "SMTP_PASS={word:14}"),
    ("env in a file", "HOST=db\nDB_PASS={pw:14}\nPORT=5432"),
    ("json password", "{\"password\": \"{pw:10}\"}"),
    ("json client secret", "\"client_secret\":\"{url:24}\","),
    ("json api key", "  \"apiKey\": \"{hex:40}\""),
    ("json escaped", "{\\\"refresh_token\\\":\\\"{b62:40}\\\"}"),
    ("json camel token", "{\"accessToken\":\"{hex:48}\",\"ok\":true}"),
    ("yaml password", "password: {pw:12}"),
    ("yaml indented token", "  token: {hex:32}"),
    ("yaml password of letters", "database:\n  password: {word:12}"),
    ("ini password of letters", "db_password={word:9}  # local"),
    ("yaml quoted secret", "secret_key: '{b64:32}'"),
    ("toml token", "api_token = \"{b62:32}\""),
    ("terraform", "  db_password = \"{pw:14}\""),
    ("js const", "const API_KEY = \"{b62:32}\";"),
    ("python argument", "client = Client(api_key=\"{b62:32}\")"),
    ("python environ", "os.environ[\"OPENAI_KEY\"] = \"{b62:32}\""),
    ("postgres url", "postgres://admin:{upw:12}@db.internal:5432/app"),
    ("mongodb srv url", "mongodb+srv://svc:{upw:16}@cluster0.example.net/db"),
    ("redis url", "redis://:{upw:14}@localhost:6379/0"),
    ("git url token", "git clone https://{b62:40}@github.com/acme/x.git"),
    ("query api key", "https://api.example.com/v1?api_key={hex:32}&page=2"),
    ("query access token", "GET /me?access_token={b62:40} 200"),
    ("presigned url", "https://b.s3.amazonaws.com/o?X-Amz-Expires=60&X-Amz-Signature={hex:64}"),
    ("azure storage", "AccountName=acme;AccountKey={b64:86}==;EndpointSuffix=core.windows.net"),
    ("sql connection string", "Server=db;User Id=sa;Password={upw:12};Encrypt=true"),
    ("jdbc url", "jdbc:mysql://h/db?user=app&password={upw:12}"),
    ("bearer header", "Authorization: Bearer {b62:40}"),
    ("basic header", "Authorization: Basic {b64:24}"),
    ("token header", "Authorization: token {hex:40}"),
    ("api key header", "curl -H \"X-API-Key: {hex:32}\" https://api.example.com"),
    ("cookie header", "Cookie: sessionid={low:32}; csrftoken={b62:32}"),
    ("set cookie header", "Set-Cookie: sid={url:40}; Path=/; HttpOnly"),
    ("curl user password", "curl -u admin:{upw:14} https://example.com/api"),
    ("mysql attached p", "mysql -u root -p{upw:12} shop"),
    ("sshpass", "sshpass -p '{pw:12}' ssh ops@host uptime"),
    ("docker login p", "docker login -u ci -p {b62:24} registry.example.com"),
    ("long password flag", "restic backup --password {pw:14} /data"),
    ("long token flag", "deploy --token {hex:40} --yes"),
    ("long api key flag", "cli --api-key={b62:32} run"),
    ("echo into sudo", "echo '{upw:12}' | sudo -S systemctl restart x"),
    ("netrc", "machine api.example.com login bob password {upw:14}"),
    ("npmrc", "//registry.npmjs.org/:_authToken={b62:36}"),
    ("private key block", "-----BEGIN RSA PRIVATE KEY-----\n{b64:64}\n{b64:64}\n{b64:40}==\n-----END RSA PRIVATE KEY-----"),
    ("openssh key block", "-----BEGIN OPENSSH PRIVATE KEY-----\n{b64:70}\n{b64:70}\n-----END OPENSSH PRIVATE KEY-----"),
    ("pgp key block", "-----BEGIN PGP PRIVATE KEY BLOCK-----\n\n{b64:64}\n{b64:64}\n={b64:4}\n-----END PGP PRIVATE KEY BLOCK-----"),
    ("key block on one line", "key: -----BEGIN PRIVATE KEY----- {b64:64} {b64:64} -----END PRIVATE KEY----- ok"),
    ("key block cut off", "-----BEGIN PRIVATE KEY-----\n{b64:64}\n{b64:64}"),
    ("key block in json", "\"private_key\": \"-----BEGIN PRIVATE KEY-----\\n{b64:64}\\n{b64:64}\\n-----END PRIVATE KEY-----\\n\""),
    ("key body line alone", "{b64:64}"),
    ("prose password", "the password is {pw:12} and it works"),
    ("prose czech password", "heslo je {upw:12}"),
    ("prose token", "my token: {b62:20}"),
    ("prose bare bearer", "send Bearer {b62:30} with it"),
    ("bare random base62", "{b62:32}"),
    ("bare random base64url", "here it is {url:43} thanks"),
    ("bare random lowercase", "value {low:40} end"),
    // Missed by the first version, found by an independent set.
    ("glued capitalised password", "password={human:10}"),
    ("dotted name password", "db.password={human:10}"),
    ("dotted name secret", "app.secret={human:10}"),
    ("password in a quoted connection string", "psql \"host=db password={human:9}\""),
    ("password with a comma", "password={word:6},{human:8}"),
    ("password with a semicolon", "PGPASSWORD={word:6};{human:8} psql"),
    ("yaml capitalised password", "  password: {human:9}"),
    ("yaml capitals password", "POSTGRES_PASSWORD: {human:10}"),
    ("yaml czech password", "heslo: {human:12}"),
    ("yaml password of two cases", "  password: {alpha:20}"),
    ("yaml block token", "  token: |\n    {b62:30}"),
    ("environment list value", "- name: API_TOKEN\n  value: {b62:30}"),
    ("czech sentence", "Heslo k routeru je {human:11}."),
    ("english sentence", "the password for the router is {pw:12}"),
    ("german password", "Passwort={pw:12}"),
    ("russian password", "пароль: {pw:12}"),
    ("spanish password", "contraseña: {pw:12}"),
    ("value continued with a backslash", "export API_TOKEN=\"{b62:20}\\\n{b62:20}\""),
    ("seed phrase", "mnemonic: {word:7} {word:7} {word:5} {word:6} {word:6} {word:8} {word:7} {word:5} {word:6} {word:7} {word:7} {word:5}"),
    ("recovery seed", "my recovery seed: {word:5} {word:7} {word:7} {word:6} {word:6} {word:8} {word:5} {word:7} {word:6} {word:7} {word:5} {word:7}"),
    ("telegram url", "https://api.telegram.org/bot{=num:9}:AA{url:33}/getMe"),
    ("hex after a naming word", "I generated the signing secret, it is {hex:64}"),
    ("hex under a naming line", "your API key:\n{hex:32}"),
    ("hex after a shared secret", "the shared secret:\n{hex:64}"),
    ("hex after a revoked key", "I revoked the old api key, new one:\n{hex:32}"),
    // Keys, recovery codes and licences typed in groups.
    ("recovery code in groups", "recovery code {cap:5}-{cap:5}-{cap:5}-{cap:5}-{cap:5}-{cap:5}"),
    ("unnamed groups after a short lead", "use A3-{cap:6}-{cap:6}-{cap:5}-{cap:5}-{cap:5}-{cap:5} to sign in"),
    ("unnamed lower case groups", "save {low:5}-{low:5}-{low:5}-{low:5}-{low:5}-{low:5} now"),
    ("unnamed mixed case groups", "it was {b62:6}_{b62:6}_{b62:6}_{b62:6}_{b62:6} then"),
    ("short licence", "license key: {cap:4}-{cap:4}-{cap:4}"),
    ("activation code on the next line", "Activation code:\n{cap:5}-{cap:5}-{cap:5}"),
    // Passwords that look like code or a variable.
    ("password with a dot", "password={word:6}.Pass{num:4}"),
    ("password like a member", "password=data.Winter{num:4}"),
    ("connection string camel password", "Server=db;User Id=sa;Password=my{alpha:6}SecretPass;"),
    ("dollar and a word", "password=$Q{word:7}"),
    ("dollar in single quotes", "DB_PASSWORD='${word:7}{num:4}'"),
    ("literal shell default", "password=${X-{human:10}}"),
    // A literal behind code.
    ("javascript default", "password: process.env.SMTP_PASS ?? '{human:10}',"),
    ("python default", "PASSWORD = os.getenv(\"PW\") or \"{human:10}\""),
    ("rust some", "password: Some(\"{human:10}\"), port: 5432"),
    // More password words and tools.
    ("dutch password", "wachtwoord: {human:10}"),
    ("portuguese password", "senha: {human:10}"),
    ("french password", "mot de passe : {human:10}"),
    ("slovak password", "Heslo na wifi: {human:10}"),
    ("zip password", "zip -P {human:10} -r backup.zip ./data"),
    ("sqlcmd password", "sqlcmd -S db -U sa -P {human:10} -Q \"select 1\""),
    ("mongosh password", "mongosh -u admin -p {human:10} --authenticationDatabase admin"),
    ("keychain password", "security add-generic-password -a bot -s deploy -w {human:10}"),
    ("samba password", "smbclient //nas/share -U 'backup%{human:10}'"),
    ("powershell secure string", "$sec = ConvertTo-SecureString \"{human:10}\" -AsPlainText -Force"),
    ("wifi psk", "    psk=\"{human:10}\""),
    ("shadow line", "root:$6${b62:16}${b62:86}:19000:0:99999:7:::"),
    ("curl long user", "curl --user=admin:{upw:12} https://example.com"),
    ("curl attached user", "curl -uadmin:{upw:12} https://example.com"),
    ("redis cli", "redis-cli -h cache -a {upw:14} ping"),
    ("htpasswd", "htpasswd -b /etc/htpasswd bob {upw:12}"),
    ("sql identified by", "CREATE USER bob IDENTIFIED BY '{upw:12}';"),
    ("link and key in compact json", "{\"url\":\"https://x.example.com/a\",\"k\":\"{b62:40}\"}"),
    ("key after a word ending in id", "android {b62:40}"),
];

/// Shapes nothing can tell from a commit hash or an id without a naming word.
/// Listed so the report says what is *not* caught.
const INDISTINGUISHABLE: &[(&str, &str)] = &[
    ("bare hex key", "{hex:40}"),
    ("bare uuid key", "{uuid:0}"),
    ("bare word password", "then type {word:12}"),
    ("word token in code", "token = {word:10}"),
    ("bare short random", "it is {b62:14}"),
    ("bare random under 32", "use {b62:24} for that"),
];

const ORDINARY: &[&str] = &[
    // Git
    "commit {hex:40}",
    "HEAD is now at {hex:12} Fix the parser timeout",
    "merge base: {hex:40} (origin/main)",
    "index {hex:7}..{hex:7} 100644",
    "* {hex:8} (HEAD -> main, origin/main) Release 0.5.0",
    "blob {hex:40}\tsrc/util.rs",
    "git cherry-pick {hex:40}",
    "reverts {hex:40} and {hex:40}",
    "https://github.com/acme/tool/commit/{hex:40}",
    "https://github.com/acme/tool/blob/{hex:40}/src/main.rs#L10",
    "refs/heads/fix/redaction-timeouts",
    "Merge pull request #4 from maroun2/fix/redaction-timeouts",
    "origin\thttps://github.com/maroun2/workmap (fetch)",
    "origin\tgit@github.com:maroun2/workmap.git (push)",
    "ssh://git@gitlab.example.org:2222/group/sub/proj.git",
    "branch feature/JIRA-1234-add-OAuth2-login-flow",
    "worktree /home/u/.t3/worktrees/app/t3code-{hex:8}",
    "stash@{0}: WIP on main: {hex:7} update",
    "author Jane Doe <jane.doe+git@example.com> 1760000000 +0200",
    // Hashes and digests
    "sha256: {hex:64}",
    "sha256sum: {hex:64}  result.tar.gz",
    "{hex:64}  dist/app-x86_64-unknown-linux-gnu.tar.gz",
    "md5 {hex:32}",
    "image: ghcr.io/acme/app@sha256:{hex:64}",
    "Digest: sha256:{hex:64}",
    "checksum = \"{hex:64}\"",
    "\"integrity\": \"sha512-{b64:86}==\",",
    "\"integrity\": \"sha1-{b64:27}=\"",
    "hash = \"sha256-{b64:43}=\";",
    "cargoHash = \"sha256-{b64:43}=\";",
    "\"narHash\": \"sha256-{b64:43}=\",",
    "outputHash = \"{nix:52}\";",
    "\"rev\": \"{hex:40}\",",
    "h1:{b64:43}=",
    "golang.org/x/crypto v0.17.0 h1:{b64:43}=",
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{b64:43} user@host",
    "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQ{b64:200} deploy",
    "SHA256:{b64:43} user@host (ED25519)",
    "integrity sha384-{b64:64}",
    // Ids
    "session {uuid:0}",
    "claude --resume {uuid:0}",
    "codex resume {uuid:0}",
    "/home/u/.claude/projects/-home-u-src-app/{uuid:0}.jsonl",
    "/tmp/claude-1000/-home-u-projects-app/{uuid:0}/scratchpad/out.log",
    "\"sessionId\":\"{uuid:0}\",\"parentUuid\":\"{uuid:0}\"",
    "request_id: {uuid:0}",
    "idempotency key {uuid:0} was reused",
    "\"tool_use_id\":\"toolu_01{b62:22}\"",
    "\"id\": \"msg_01{b62:22}\",",
    "request req_011C{b62:20} failed with 529",
    "call_{b62:24} returned",
    "ses_{b62:26} opencode session",
    ":message:5f2c9a10:l5",
    "workmap expand inkwell:session:5f2c9a10",
    "remote:github.com/acme/tool@{hex:12}:README.md#usage",
    "node session-{hex:12} -> file-{hex:12}",
    "drive file id 1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms",
    "https://docs.google.com/document/d/1{url:43}/edit",
    "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
    "container {hex:64} exited",
    "pod api-7d9f8b6c5-x2kqz is Running",
    "arn:aws:iam::123456789012:role/service-role/AWSLambdaBasicExecutionRole",
    "trace_id={hex:32} span_id={hex:16}",
    "ETag: \"{hex:32}\"",
    "order 9400111899223344556677",
    "MAC aa:bb:cc:dd:ee:ff at 192.168.1.20",
    "ipv6 fe80::1ff:fe23:4567:890a%eth0",
    "ASIN B0DXYZ1234 ISBN 978-3-16-148410-0",
    "device id R58M12ABCDE",
    // Paths and file names
    "/nix/store/{nix:32}-glibc-2.39-52/lib/ld-linux-x86-64.so.2",
    "/nix/store/{nix:32}-python3-3.13.18-env/bin/python3",
    "/nix/store/{nix:32}-nixos-system-buildbox-26.05.20261001.{hex:7}",
    "ls -d /nix/store/{nix:32}-cargo-1.99.1",
    "{nix:32}-rustc-wrapper-1.95.0.drv",
    "PATH=/run/current-system/sw/bin:/home/u/.nix-profile/bin",
    "/home/u/projects/recipe-box/garden-planner/build/interior-v2-final.pdf",
    "output/review-2026-03-14/dashboard/evidence/garden/img/r5-window-meadow.jpg",
    "IMG_20261224_153012_HDR.jpg",
    "Screenshot_2026-12-24-15-30-12-123_com.android.chrome.png",
    "garden-planner-guide-interior-8x10-bleed-v12-final-reviewed.pdf",
    "target/release/deps/libserde_json-{hex:16}.rlib",
    "node_modules/.pnpm/@babel+core@7.24.0/node_modules/@babel/core/lib/index.js",
    "dist/assets/index-BxT9q2Lm.js",
    "static/js/main.{hex:8}.chunk.js",
    "~/.local/state/workmap/index.db",
    "src/components/AuthTokenProvider.tsx",
    "docs/api-keys.md",
    "tests/test_password_reset_flow_returns_400.py",
    "secrets/prod.env.example",
    "C:\\Users\\jane\\AppData\\Local\\Temp\\build-2026\\out.log",
    "com.example.android.MainActivity$$ExternalSyntheticLambda0",
    "org/springframework/security/oauth2/client/OAuth2AuthorizedClientService.class",
    // Versions and numbers
    "rustc 1.95.0 (59807616e 2026-04-14)",
    "workmap 0.5.0 (rev {hex:12}-dirty; release; x86_64-unknown-linux-gnu)",
    "nixpkgs-26.05pre900000.{hex:12}",
    "\"version\": \"0.0.0-experimental-{hex:8}-20261001\"",
    "v2.1.302-canary.14+build.20261224",
    "claude-sonnet-5-6 and claude-haiku-5-5-20261001",
    "2026-12-24T15:58:56.123456+01:00",
    "took 34.578s, 12345678 bytes, 99.9% done",
    "version = \"=0.32.1\"",
    // Code that mentions secrets
    "let token = parser.next_token();",
    "let token = self.tokens[self.pos].clone();",
    "fn tokenize(input: &str) -> Vec<Token> {",
    "pub token: TokenKind,",
    "password: str",
    "password: Optional[str] = None",
    "api_key: string;",
    "secret: Option<String>,",
    "const token = await getAccessToken();",
    "const apiKey = process.env.OPENAI_API_KEY;",
    "api_key = os.environ[\"OPENAI_API_KEY\"]",
    "password = request.form.get('password')",
    "if password == confirm_password:",
    "token = jwt.encode(payload, SECRET_KEY, algorithm=\"HS256\")",
    "self.auth_token = config.auth_token",
    "for key, value in headers.items():",
    "sort_key=lambda item: item.name",
    "primary_key=True, foreign_key=users.id",
    "cache-key: v1-deps-{{ checksum \"Cargo.lock\" }}",
    "key: ${{ runner.os }}-cargo-${{ hashFiles('**/Cargo.lock') }}",
    "token: ${{ secrets.GITHUB_TOKEN }}",
    "GH_TOKEN: ${{ github.token }}",
    "password: ${DB_PASSWORD}",
    "PASSWORD=\"$(cat /run/secrets/db_password)\"",
    "TOKEN=$(gh auth token)",
    "export API_KEY=$OPENAI_KEY",
    "api_key: <your-api-key>",
    "password: ********",
    "PASSWORD=changeme",
    "Authorization: Bearer $TOKEN",
    "Authorization: Bearer <token>",
    "curl -H \"Authorization: Bearer ${ACCESS_TOKEN}\" https://api.example.com/v1/me",
    "--token \"$GH_TOKEN\"",
    "--password-file /run/agenix/restic-password",
    "services.x.passwordFile = config.age.secrets.smtp.path;",
    "sops.secrets.\"grafana/admin_password\" = { };",
    "secretName: tls-wildcard-example-com",
    "token_url = \"https://oauth2.googleapis.com/token\"",
    "auth_type = \"oauth2\"",
    "max_tokens=4096 temperature=0.7",
    "input_tokens: 182345, output_tokens: 2210, cache_read_input_tokens: 90112",
    "\"token_count\": 153422,",
    "TOKENIZERS_PARALLELISM=false",
    "SSH_AUTH_SOCK=/run/user/1000/ssh-agent.socket",
    "PasswordAuthentication no",
    "PermitRootLogin prohibit-password",
    "PUBLIC_KEY_PATH=/etc/ssl/certs/public.pem",
    "key=value pairs are split on the first equals sign",
    "pass the --no-hooks flag to skip them",
    "tests: 122 passed; 0 failed",
    "Bypass: the authentication check happens in middleware.rs",
    "the token was rejected: invalid_grant",
    "Refresh tokens expire after 7 days for apps in testing mode.",
    "See the password reset section of README.md",
    "set a secret in Settings > Secrets and variables > Actions",
    // Command lines where -p and friends are not passwords
    "mkdir -p /home/u/projects/app/src/components",
    "ssh -p 2222 deploy@host.example.com",
    "docker run -p 8080:80 -p 127.0.0.1:5432:5432 nginx:1.27-alpine",
    "cargo test -p workmap --locked",
    "claude -p \"review the diff\" --model haiku",
    "cp -p config.toml config.toml.bak",
    "nmap -p 22,80,443 10.0.0.0/24",
    "scp -P 2222 -p build.tar.gz u@host:/tmp/",
    "mysql -u root -p shop",
    "docker login --password-stdin",
    "curl -u \"$USER:$PASS\" https://example.com",
    "git commit -m \"Rotate the API token handling\"",
    "gh secret set NPM_TOKEN < token.txt",
    "tar -xzpf backup.tar.gz -C /var/lib",
    "rsync -az --chown=www-data:www-data dist/ host:/srv/www/",
    // URLs
    "https://example.com/users/jane?tab=repositories&page=2",
    "https://example.com/path/to/page#section-3",
    "http://127.0.0.1:8140/index.html?v={hex:8}",
    "postgres://app@localhost:5432/app_development",
    "amqp://localhost:5672/%2f",
    "https://accounts.google.com/o/oauth2/v2/auth?response_type=code&scope=openid",
    "https://registry.npmjs.org/@types/node/-/node-22.1.0.tgz",
    "mailto:support@example.com",
    "https://www.amazon.com/dp/B0DXYZ1234?ref=sr_1_3",
    // Identifiers and prose
    "AbstractSingletonProxyFactoryBeanDefinitionParser2",
    "getUserById2AndRefreshOAuth2SessionIfExpired",
    "test_parse_iso_handles_utf8_offsets_without_panicking_2026",
    "WORKMAP_STALE_HOURS=48 WORKMAP_HOOK_BUDGET=1500",
    "LIBSQLITE3_SYS_USE_PKG_CONFIG=1",
    "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=clang",
    "mcp__claude_ai_Google_Drive__search_files",
    "error[E0502]: cannot borrow `self.items` as mutable",
    "thread 'main' panicked at src/scan.rs:484:27:",
    "XMLHttpRequest2EventTargetUploadProgressHandlerV3",
    "iPhone15ProMax-portrait-1290x2796",
    "data-testid=\"login-form-password-input\"",
    "class=\"btn btn-primary mt-4 px-6 py-2 rounded-2xl shadow-lg\"",
    "--color-surface-2: #1a1b26;",
    "UklGRg is the start of a RIFF file in base64",
    "Žluťoučký kůň úpěl ďábelské ódy",
    "heslo si změňte v nastavení účtu",
    "The hang is the retry helper: it retries a timed-out read three times without a deadline.",
    "docker compose -f docker-compose.prod.yml up -d --build",
    "nix-build -I nixpkgs=flake:nixpkgs --argstr rev \"$(git rev-parse --short=12 HEAD)\"",
    "SELECT token, expires_at FROM sessions WHERE user_id = ?1;",
    "ALTER TABLE users ADD COLUMN password_hash TEXT NOT NULL;",
    "location /auth/ { proxy_pass http://127.0.0.1:4180; }",
    "[dependencies.rusqlite]",
    "\"keywords\": [\"git\", \"worktree\", \"agents\"],",
    "- [x] rotate keys every 90 days (see runbook)",
    // Public ids, slugs with hashes, drawing data
    "channel UC{url:22} uploaded 3 videos",
    "https://www.youtube.com/playlist?list=PL{url:32}",
    "playlistItem UU{url:22} fetched",
    "<path d=\"M8 66V17h2v2H4v-2h2v-7c0-2.2 1.8-4 4-4h4v-2h-4z\"/>",
    "Notes-On-Layout-for-the-garden-guide-{hex:32}.md",
    "Ep07-Paint-The-Garden-Gate-{hex:16}.mp4",
    "password: str | None  # see PasswordResetTokenGeneratorFactory2",
    "token = sha256Sum(buffer2)",
    "secret_manager.get_secret_version(name)",
    "PRIMARY_KEY=user_id",
    "password: string",
    "  password: required",
    "password = confirm_password",
    "  db_password: String,",
    "password = password",
    "  password: varchar",
    "pub password: str,",
    "    password = username",
    "PWD=/home/u/projects/app",
    // Seen wrongly hidden in real text
    "expand remote:github.com/acme/secret-tool:README.md#usage",
    "see acme/token-service:docs/v2.md",
    "function deriveSharedKey(ourSecret: Uint8Array, peerPublicKey: Uint8Array)",
    "Stripe account acct_1{b62:15}, price price_1{b62:23}",
    "STRIPE_PUBLISHABLE_KEY=pk_live_{b62:40}",
    "RESEND_API_KEY=re_xxxxxxxxx",
    "calendar {low:40}@group.calendar.google.com",
    // Damaged by the first version, found by an independent set.
    "<img src=\"data:image/png;base64,iVBORw0KGgo{b64:60}==\">",
    "background: url(data:image/jpeg;base64,{b64:300});",
    "\"data\": \"iVBORw0KGgo{b64:300}\"",
    "-----BEGIN CERTIFICATE-----\n{b64:64}\n{b64:64}\n-----END CERTIFICATE-----",
    "-----BEGIN PUBLIC KEY-----\n{b64:64}\n-----END PUBLIC KEY-----",
    "password: xxxxxxxx",
    "_ZN4core3ptr13drop_in_place17h{hex:16}E",
    "function a(b,c){return b.key===c?b.token:null}var d={key:e.key,value:f}",
    "PASS: tests/unit/parser.test.js",
    "pass: 133/134",
    "1st pass: 4096 rows",
    "input_token: 150000",
    "total_token=2048576",
    "password: incorrect",
    "password: disabled",
    "password: missing",
    "PWD=/Volumes/Data/Projects",
    // Code and formats around `password=`.
    "token=self.token)",
    "client(password=db_password, host=h)",
    "password=getpass.getpass()",
    "secret=os.getenv(\"APP_SECRET\")",
    "password=%s",
    "password={password}",
    "url = \"?password=\" + password + \"&x=1\"",
    "  password: hashedPassword",
    "  password: Optional",
    "  sharedSecret: Uint8Array",
    "    password: SecretStr",
    "    token: AccessToken",
    "  secret: SecretKey",
    "  token: CsrfToken",
    "  password: TextField",
    "secret of the previous commit {hex:40}",
    // Groups that are no key.
    "ECDHE-ECDSA-CHACHA20-POLY1305",
    "py38-py39-py310-py311",
    "sha1-sha256-sha384-sha512",
    "int8_int16_int32_int64_uint8_uint16",
    "STM32-F103-C8T6",
    "group 7f3c-9a12-4b8e-4d21-0c5d-77aa-91ff done",
    "2026-12-24-1730",
    "+420-777-123-456",
    "build-2024q3-v2final-node",
    "backup of node-sda1-data-2024",
    "license: BSD-3-Clause",
    "recovery-2024-12-01",
    "product key: see the sticker",
    // Variables and code that stay readable.
    "password=$DB_PASS",
    "password=$dbPass",
    "password=$db_password",
    "$c = New-Object Net.NetworkCredential -ArgumentList $u; password=$Password",
    "token=$Token",
    "api_token=$ApiKey",
    "this.password=newPassword;",
    "this.password=config.dbPassword",
    "scp -P 2222 -p build.tar.gz u@host:/tmp/",
    "mongosh -p --authenticationDatabase admin",
    "smbclient -U guest //nas/public -N",
    "const token = req.headers.token || \"\";",
    "const tokenType = t.tokenType || \"Bearer\"",
    "password = os.getenv(\"PW\") or \"\"",
    // Damaged by bd4bbfc.
    "- name: TOKEN_ISSUER\n  value: https://auth.example.org/realms/main",
    "token contract 0x{hex:40}",
    "secret scanning fixed in {hex:40}",
    "export const AUTH_TOKEN_KEY = 'auth_token';",
    "\"forgotPassword\": \"Forgot your password?\",",
    "signature=sha256",
    "sig=sha256&v=2",
];

fn measure(redact: fn(&str) -> String, shapes: &[(&str, &str)], rounds: usize) -> (usize, usize, Vec<String>) {
    let (mut hit, mut all, mut missed) = (0, 0, Vec::new());
    for (i, (name, template)) in shapes.iter().enumerate() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ (i as u64 + 1) << 7);
        let mut bad = 0;
        let mut sample = String::new();
        for _ in 0..rounds {
            let (text, mut secrets) = rng.expand(template);
            if secrets.is_empty() {
                secrets = vec![String::new()];
            }
            let out = redact(&text);
            all += 1;
            if secrets.iter().any(|s| !s.is_empty() && leaks(&out, s)) {
                bad += 1;
                sample = out;
            } else {
                hit += 1;
            }
        }
        if bad > 0 {
            missed.push(format!("{name}: {bad}/{rounds} leaked, e.g. {sample:?}"));
        }
    }
    (hit, all, missed)
}

fn false_alarms(redact: fn(&str) -> String, lines: &[&str], rounds: usize) -> (usize, usize, Vec<String>) {
    let (mut wrong, mut all, mut which) = (0, 0, Vec::new());
    for (i, template) in lines.iter().enumerate() {
        let mut rng = Rng(0xD1B5_4A32_D192_ED03 ^ (i as u64 + 1) << 9);
        let mut bad = 0;
        let mut sample = String::new();
        let rounds = if template.contains(':') && template.contains('{') { rounds } else { 1 };
        for _ in 0..rounds {
            let (text, _) = rng.expand(template);
            let out = redact(&text);
            all += 1;
            if out != text {
                wrong += 1;
                bad += 1;
                sample = out;
            }
        }
        if bad > 0 {
            which.push(format!("{bad}/{rounds}: {sample:?}"));
        }
    }
    (wrong, all, which)
}

#[test]
fn redacting_twice_changes_nothing() {
    let mut rng = Rng(7);
    let all = SECRETS.iter().map(|s| s.1).chain(ORDINARY.iter().copied());
    for template in all {
        let (text, _) = rng.expand(template);
        let once = redact(&text);
        assert_eq!(redact(&once), once, "{text:?}");
    }
}

#[test]
fn line_numbers_survive() {
    let mut rng = Rng(11);
    for (name, template) in SECRETS {
        let (text, _) = rng.expand(&format!("first\n{template}\r\nlast\n"));
        let out = redact(&text);
        assert_eq!(out.matches('\n').count(), text.matches('\n').count(), "{name}: {out:?}");
        assert!(out.starts_with("first\n") && out.ends_with("\r\nlast\n"), "{name}: {out:?}");
    }
}

#[test]
fn a_secret_at_the_clip_edge_does_not_show() {
    let (text, secrets) = Rng(3).expand("ghp_{b62:36}");
    for width in [20, 30, 40, 45] {
        let shown = crate::util::redact_clip(&format!("deploy with {text} today"), width);
        assert!(!leaks(&shown, &secrets[0]), "{width}: {shown}");
    }
    // A huge paste is only redacted as far as it can be shown.
    let big = format!("password: {} {}", "Zq9!kd83LmX", "word ".repeat(400_000));
    assert_eq!(crate::util::redact_clip(&big, 24), "password: [redacted] wo…");
}

#[test]
fn stored_text_of_an_old_index_is_redacted_on_open() {
    let t = crate::testutil::TempDir::new("redact-db");
    let path = t.path().join("index.db");
    let (secret, _) = Rng(5).expand("DB_PASSWORD={pw:16}");
    {
        let c = crate::db::open(&path).unwrap();
        c.execute("INSERT INTO passages(kind,node_id,text,title,origin) VALUES('message','n',?1,'deploy notes','src:gone')", [&secret]).unwrap();
        let meta = serde_json::json!({"first_prompt": {"ts": 1, "text": secret, "line": 2}}).to_string();
        c.execute("INSERT INTO nodes(id,kind,label,meta) VALUES('n','session',?1,?2)", [&secret, &meta]).unwrap();
        c.execute_batch("PRAGMA user_version=6;").unwrap();
    }
    let c = crate::db::open(&path).unwrap();
    for query in ["SELECT text FROM passages", "SELECT label FROM nodes", "SELECT meta ->> '$.first_prompt.text' FROM nodes"] {
        let got: String = c.query_row(query, [], |r| r.get(0)).unwrap();
        assert_eq!(got, "DB_PASSWORD=[redacted]", "{query}");
    }
    for fts in ["passages_fts", "passages_stem"] {
        c.execute_batch(&format!("INSERT INTO {fts}({fts}, rank) VALUES('integrity-check', 1);")).unwrap();
    }
}

/// 0.5.0 hid any word with `password=`, `token=` or `secret=` in it. Whatever
/// it hid that way stays hidden, except what plainly is no secret.
#[test]
fn nothing_hidden_by_the_old_rules_under_a_name_shows() {
    let mut rng = Rng(21);
    let names = ["password", "PASSWORD", "Password", "db.password", "db_password", "pgpassword", "x-password", "token", "api_token", "TOKEN", "secret", "app.secret", "client_secret"];
    let frames = [
        "{n}={v}",
        "export {n}={v}",
        "--{n}={v} --x",
        "psql \"host=db {n}={v}\"",
        "GET /p?{n}={v}&page=2",
        "a=b,{n}={v}",
        "run with {n}={v} now",
        "f({n}={v})",
        "{n}=\"{v}\"",
        "{n}='{v}'",
        "{n}={v}\n",
        "if {n}==\"{v}\": pass",
        "Server=db;User Id=sa;{n}={v};",
    ];
    let mut values: Vec<String> = [
        // Words people type as passwords, and shapes that look like something else.
        "Welcome123",
        "Summer.Pass2024",
        "data.Winter2025",
        "mySecretPass",
        "$Money",
        "Liverpool7",
        "Sunshine1",
        "Tr0ubadour",
        "Football99",
        "welcome123",
        "Welcome",
        "hunterhunter",
        "abc",
        "letmein",
        "Summer_time",
        "john.smith",
        "Abc,def123",
        "Ab;cd99x",
        "Ab&cd99x",
        "Ab|cd99x",
        "Ab<cd99x",
        "Ab\\cd99x",
        "Ab(cd99x",
        "Abc(def",
        "TRdTnItilg",
        "MySecretPassword",
        "my_secret_pass",
        "123456789012",
        "yourmomsbirthday",
        "correcthorsebatterystaplecorrect2024",
    ]
    .iter()
    .map(|v| v.to_string())
    .collect();
    for kind in ["{pw:12}", "{pw:5}", "{human:10}", "{alpha:12}", "{hex:32}", "{word:7}", "{b64:40}", "{low:20}", "{num:12}", "{uuid:0}"] {
        values.extend((0..20).map(|_| rng.expand(kind).0));
    }
    let mut compared = 0;
    for v in &values {
        for n in names {
            for f in frames {
                // A call with a variable for an argument: code, not a literal.
                if f.starts_with("f(") && (v == "my_secret_pass" || v == "mySecretPass") {
                    continue;
                }
                let text = f.replace("{n}", n).replace("{v}", v);
                if leaks(&old::redact(&text), v) {
                    continue;
                }
                compared += 1;
                let out = redact(&text);
                // Without the name, which may share letters with the value.
                assert!(!leaks(&out.replacen(n, "", 1), v), "{text:?} -> {out:?}");
            }
        }
    }
    assert!(compared > 10_000, "{compared}");
    // The exceptions, on purpose: these stay readable though 0.5.0 hid them.
    for text in [
        "password=$DB_PASSWORD",
        "password=${DB_PASSWORD}",
        "password=<your-password>",
        "PASSWORD=changeme",
        "password=None)",
        "password=password",
        "token=self.token",
        "password=getpass.getpass()",
        "secret=os.environ[\"X\"]",
        "connect(password=db_password)",
        "f(password=my_secret_pass)",
        "this.password=newPassword;",
        "password=$Password",
        "input_token=1500000000",
        "password=./secrets/db",
        "password=%s",
        "token={token_value}",
    ] {
        assert_eq!(redact(text), text);
    }
}

/// Every column of every table, as text.
fn everything(c: &rusqlite::Connection) -> String {
    let list = |sql: &str| -> Vec<String> { c.prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect() };
    let mut all = String::new();
    for table in list("SELECT name FROM sqlite_master WHERE type='table'") {
        for column in list(&format!("SELECT name FROM pragma_table_info('{table}')")) {
            let got = list(&format!("SELECT CAST(coalesce(\"{column}\",'') AS TEXT) FROM \"{table}\" WHERE typeof(\"{column}\")<>'blob'"));
            for value in got {
                all.push_str(&value);
                all.push('\n');
            }
        }
    }
    all.to_ascii_lowercase()
}

/// Any eight characters of the secret, in any case, in the database or its log.
/// Search indexes store lowercased words and share prefixes between them.
fn on_disk(db: &std::path::Path, secret: &str) -> bool {
    let mut bytes = std::fs::read(db).unwrap();
    bytes.extend(std::fs::read(format!("{}-wal", db.display())).unwrap_or_default());
    bytes.make_ascii_lowercase();
    let secret = secret.to_ascii_lowercase();
    let windows: std::collections::HashSet<&[u8]> = secret.as_bytes().windows(8).collect();
    bytes.windows(8).any(|w| windows.contains(w))
}

/// An index as 0.5.0 left it: the secret in every column that holds free text.
fn old_index(path: &std::path::Path, version: i64) -> String {
    let secret = Rng(5).expand("{b62:24}").0;
    let line = format!("DB_PASSWORD={secret}");
    let c = crate::db::open(path).unwrap();
    let meta = serde_json::json!({"title": line, "description": line, "first_prompt": {"ts": 1, "text": line, "line": 2}}).to_string();
    c.execute("INSERT INTO nodes(id,kind,label,meta) VALUES('n','session',?1,?2)", [&line, &meta]).unwrap();
    let slug = crate::util::slug(&line);
    c.execute("INSERT INTO passages(kind,node_id,loc,title,heading,text,origin) VALUES('doc','n',?1,?2,?2,?2,'src:gone')", [&slug, &line]).unwrap();
    c.execute("INSERT INTO excerpts(node_id,line,heading,text) VALUES('n',1,?1,?1)", [&line]).unwrap();
    c.execute("INSERT INTO edges(src,dst,kind,strength,note,origin) VALUES('n','m','k','inferred',?1,'o')", [&line]).unwrap();
    c.execute("INSERT INTO raw_links(origin,repo_id,checkout_id,kind,raw,source_path,line,note) VALUES('o','r','c','doc_url','u','p',1,?1)", [&line]).unwrap();
    c.execute("INSERT INTO remote_repos(provider,host,identity,namespace,name,url,description,fetched_at) VALUES('gh','h','i','n','m','u',?1,0)", [&line]).unwrap();
    c.execute_batch(&format!("PRAGMA user_version={version};")).unwrap();
    assert!(on_disk(path, &secret) && everything(&c).contains(&secret.to_ascii_lowercase()));
    secret
}

fn version(c: &rusqlite::Connection) -> i64 {
    c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap()
}

/// Checked while the connection is open: closing it would tidy the log and
/// hide a miss.
fn assert_clean(c: &rusqlite::Connection, path: &std::path::Path, secret: &str) {
    assert_eq!(version(c), crate::db::PARSER_VERSION);
    let all = everything(c);
    assert!(!all.contains(&secret.to_ascii_lowercase()), "{all}");
    assert!(!on_disk(path, secret), "old bytes are still in the file");
    for fts in ["passages_fts", "passages_stem"] {
        c.execute_batch(&format!("INSERT INTO {fts}({fts}, rank) VALUES('integrity-check', 1);")).unwrap();
    }
}

#[test]
fn an_old_index_is_cleaned_down_to_its_bytes() {
    let t = crate::testutil::TempDir::new("redact-bytes");
    // 6 is 0.5.0; 7 an unreleased build that cleaned less.
    for from in [6, 7] {
        let path = t.path().join(format!("{from}.db"));
        let secret = old_index(&path, from);
        let c = crate::db::open(&path).unwrap();
        assert_clean(&c, &path, &secret);
        let loc: String = c.query_row("SELECT loc FROM passages", [], |r| r.get(0)).unwrap();
        assert_eq!(loc, "db_passwordredacted");
    }
}

#[test]
fn an_interrupted_cleaning_is_finished_by_the_next_run() {
    let t = crate::testutil::TempDir::new("redact-cut");
    let path = t.path().join("index.db");
    let secret = old_index(&path, 6);
    {
        // Stopped after the rows were rewritten, before the file was.
        let c = rusqlite::Connection::open(&path).unwrap();
        crate::db::redact_stored(&c).unwrap();
        assert_eq!(version(&c), 6);
    }
    let c = crate::db::open(&path).unwrap();
    assert_clean(&c, &path, &secret);
}

#[test]
fn a_reader_in_the_way_leaves_the_cleaning_for_later() {
    let t = crate::testutil::TempDir::new("redact-busy");
    let path = t.path().join("index.db");
    let secret = old_index(&path, 6);
    let reader = rusqlite::Connection::open(&path).unwrap();
    reader.execute_batch("BEGIN; SELECT count(*) FROM passages;").unwrap();
    let c = crate::db::open(&path).unwrap();
    assert_eq!(version(&c), 6, "not marked done while the old bytes may remain");
    drop(c);
    drop(reader);
    let c = crate::db::open(&path).unwrap();
    assert_clean(&c, &path, &secret);
}

#[test]
fn a_secret_in_a_heading_is_stored_nowhere() {
    let t = crate::testutil::TempDir::new("redact-head");
    let home = t.path();
    let repo = home.join("projects/demo");
    let (a, b) = (Rng(31).expand("{human:14}").0, Rng(32).expand("{b62:30}").0);
    let readme = format!("# Admin password={a}\n\nHow to get in, see `run.sh`.\n\n## token: {b}\n\nRotate it monthly.\n");
    crate::testutil::write(&repo.join("README.md"), &readme);
    crate::testutil::write(&repo.join("run.sh"), "echo\n");
    crate::testutil::git(&repo, &["init", "-q"]);
    crate::testutil::commit_all(&repo, "docs");
    let env = crate::config::Env::with_home(home);
    let mut c = crate::db::open(&env.db_path()).unwrap();
    crate::scan::run(&env, &mut c, &crate::scan::ScanOpts::default()).unwrap();
    let repo_node = crate::overview::resolve_target(&c, &repo.to_string_lossy()).unwrap().unwrap();
    let shown = crate::overview::context(&c, &repo_node, &crate::overview::Limits::default()).unwrap();
    let all = everything(&c);
    assert!(all.contains("admin password=[redacted]"), "the README is indexed: {all}");
    for secret in [a, b] {
        assert!(!all.contains(&secret.to_ascii_lowercase()), "{all}");
        assert!(!leaks(&shown, &secret), "{shown}");
        assert!(!on_disk(&env.db_path(), &secret));
    }
    let slugs: Vec<String> = crate::docs::sections(&readme).into_iter().map(|s| s.slug).collect();
    assert_eq!(slugs, ["admin-passwordredacted", "token-redacted"]);
}

/// Inputs built to make a careless scanner look back or ahead again and again.
/// Twice the text may take at most about twice as long.
#[test]
fn time_grows_linearly_on_awkward_input() {
    let shapes = [
        "a",
        "=",
        "://",
        "@",
        "password=",
        "token: \"",
        "-----BEGIN PRIVATE KEY----- ",
        "-----BEGIN ",
        "x://a@",
        "--password ",
        "Cookie: a=b; ",
        "sk-",
        "eyJ.",
        "AbC1-",
        "password is ",
        "curl -u ",
        "key ",
        "\\\"",
        "cookie=x=",
        "pass=a=",
        "password=)",
        "secret='",
        "cookie=a=",
        "token: |\n",
        "name: token\nvalue: ",
        "password=a,",
        "password: word ",
        "password: abcdefgh ",
        "seed ",
        "$6$",
        "IDENTIFIED BY ",
        "api.telegram.org/bot",
        "-----BEGIN CERTIFICATE----- ",
        "htpasswd -b ",
        "AB12C-",
        "recovery AB12-CD34-EF56 ",
        "password || \"",
    ];
    let time = |text: &str| {
        (0..3)
            .map(|_| {
                let t = busy();
                std::hint::black_box(redact(text));
                busy() - t
            })
            .min()
            .unwrap()
    };
    for shape in shapes {
        // The closing run trips code that trims or looks back from the end.
        let build = |size: usize| shape.repeat(size / shape.len()) + &")".repeat(size / 8);
        let (small, large) = (build(32 << 10), build(256 << 10));
        let (a, b) = (time(&small), time(&large));
        // Eight times the text: linear is 8x, quadratic 64x.
        assert!(b < a * 24 + std::time::Duration::from_millis(60), "{shape:?}: {a:?} for 32 KiB, {b:?} for 256 KiB");
    }
}

/// Old and new on the same text in one process, so machine load hits both.
#[test]
#[ignore = "timing; run with --release"]
fn redact_speed() {
    let mut rng = Rng(9);
    let mut log = String::new();
    let mut n = 0;
    while log.len() < 20 << 20 {
        let (line, _) = rng.expand(ORDINARY[n % ORDINARY.len()]);
        log.push_str(&line);
        log.push(' ');
        if n % 7 == 0 {
            log.push('\n');
        }
        if n % 500 == 0 {
            log.push_str(&rng.expand(SECRETS[n / 500 % SECRETS.len()].1).0);
            log.push('\n');
        }
        n += 1;
    }
    // Messages reach `redact` in pieces of this size.
    let messages: Vec<&str> = {
        let mut out = Vec::new();
        let mut rest = log.as_str();
        while !rest.is_empty() {
            let cut = rest.char_indices().nth(4800).map_or(rest.len(), |x| x.0);
            out.push(&rest[..cut]);
            rest = &rest[cut..];
        }
        out
    };
    let time = |f: fn(&str) -> String| {
        (0..5)
            .map(|_| {
                let t = busy();
                for m in &messages {
                    std::hint::black_box(f(m));
                }
                busy() - t
            })
            .min()
            .unwrap()
    };
    let (before, after) = (time(old::redact), time(redact));
    let mib = log.len() as f64 / (1 << 20) as f64;
    println!("{mib:.1} MiB in {} messages: old {before:?} ({:.0} MiB/s), new {after:?} ({:.0} MiB/s)", messages.len(), mib / before.as_secs_f64(), mib / after.as_secs_f64());
}

#[test]
#[ignore = "prints hit and false alarm rates"]
fn redact_report() {
    for (rules, f) in [("0.5.0", old::redact as fn(&str) -> String), ("now", redact)] {
        println!("== {rules}");
        let (hit, all, missed) = measure(f, SECRETS, 200);
        let whole = SECRETS.len() - missed.len();
        println!("SECRETS: {} shapes, {whole} always hidden; {hit}/{all} samples hidden ({:.2}%)", SECRETS.len(), 100.0 * hit as f64 / all as f64);
        if rules == "now" {
            missed.iter().for_each(|m| println!("  {m}"));
        }
        let (wrong, n, which) = false_alarms(f, ORDINARY, 200);
        println!("ORDINARY: {} lines, {} changed at least once; {wrong}/{n} samples changed ({:.2}%)", ORDINARY.len(), which.len(), 100.0 * wrong as f64 / n as f64);
        if rules == "now" {
            which.iter().for_each(|m| println!("  {m}"));
        }
        let (hit, all, _) = measure(f, INDISTINGUISHABLE, 200);
        println!("NOT TELLABLE (not counted above): {hit}/{all} hidden");
    }
}

#[test]
fn every_secret_shape_is_hidden() {
    assert!(SECRETS.len() >= 60);
    // A shape with no naming word rests on randomness alone: a few unlucky
    // strings in a hundred look like words, so those are held to 98 %.
    for shape in SECRETS {
        let random = ["key body line alone", "key after a word ending in id", "link and key in compact json"];
        // Letters alone give the least to go on.
        // Random groups now and then hold no digit, or read like words.
        let groups = ["recovery code", "short licence", "activation code"].iter().any(|w| shape.0.starts_with(w));
        let floor = if shape.0.starts_with("unnamed") {
            180
        } else if groups || shape.0 == "yaml password of two cases" {
            190
        } else if shape.0.starts_with("bare random") || random.contains(&shape.0) {
            196
        } else {
            200
        };
        let (hit, _, missed) = measure(redact, std::slice::from_ref(shape), 200);
        assert!(hit >= floor, "{}", missed.join("\n"));
    }
}

#[test]
fn ordinary_text_stays_as_it_is() {
    assert!(ORDINARY.len() >= 200, "{}", ORDINARY.len());
    let (_, _, which) = false_alarms(redact, ORDINARY, 200);
    assert!(which.is_empty(), "{}", which.join("\n"));
}

/// The 0.5.0 rules, kept to compare speed against.
mod old {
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
}
