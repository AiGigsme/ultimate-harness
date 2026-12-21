//! Pure command risk classifier for the Workbench (v0.16).
//!
//! Code decides the effective risk class; a pack may only raise it.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskClass {
    ReadOnly,
    Build,
    Writes,
    Network,
}

impl RiskClass {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "read_only" | "readonly" => Some(RiskClass::ReadOnly),
            "build" => Some(RiskClass::Build),
            "writes" => Some(RiskClass::Writes),
            "network" => Some(RiskClass::Network),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RiskClass::ReadOnly => "read_only",
            RiskClass::Build => "build",
            RiskClass::Writes => "writes",
            RiskClass::Network => "network",
        }
    }
}

/// Check the existing tools denylist and compute the effective risk class:
/// `max(declared, classify(command))`. A pack can only raise risk.
pub fn effective_class(command: &str, declared: Option<&str>) -> Result<RiskClass, String> {
    crate::tools::command_risk(command)?;
    let classified = classify(command);
    if let Some(raw) = declared {
        let d = RiskClass::parse(raw).ok_or_else(|| {
            format!("invalid declared risk `{raw}` (expected read_only, build, writes, or network)")
        })?;
        return Ok(classified.max(d));
    }
    Ok(classified)
}

/// Classify a shell command into its highest-risk segment. If any
/// `$(...)` or backtick substitution is present, the result is at least Writes.
pub fn classify(command: &str) -> RiskClass {
    let has_subst = command.contains("$(") || command.contains('`');
    let unmodeled = has_unmodeled_shell_syntax(command);
    let segments = split_segments(command);
    let mut max = RiskClass::ReadOnly;
    for seg in segments {
        let c = classify_segment(&seg);
        if c > max {
            max = c;
        }
    }
    // Subshells/groups, process substitution, heredocs, line continuations and
    // unmatched quotes are not analyzed: fail upward to at least Writes.
    if (has_subst || unmodeled) && max < RiskClass::Writes {
        max = RiskClass::Writes;
    }
    max
}

/// Shell syntax the classifier does not model: outside quotes `(`, `)`, `{`,
/// `}`, process substitution `<(`, `>(`, heredocs `<<`/`<<<`, backslash-newline,
/// or an unmatched quote. Any hit makes the whole command at least Writes.
fn has_unmodeled_shell_syntax(command: &str) -> bool {
    let chars: Vec<char> = command.chars().collect();
    let mut quote: Option<char> = None;
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            if c == '\\' && q == '"' && i + 1 < chars.len() {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                i += 1;
            }
            '\\' => {
                if i + 1 < chars.len() && chars[i + 1] == '\n' {
                    return true;
                }
                if i + 2 < chars.len() && chars[i + 1] == '\r' && chars[i + 2] == '\n' {
                    return true;
                }
                i += 2;
            }
            '(' | ')' | '{' | '}' => return true,
            '<' => {
                if i + 1 < chars.len() && (chars[i + 1] == '(' || chars[i + 1] == '<') {
                    return true;
                }
                i += 1;
            }
            '>' => {
                if i + 1 < chars.len() && chars[i + 1] == '(' {
                    return true;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    quote.is_some()
}

/// Split on shell control operators outside single/double quotes.
fn split_segments(command: &str) -> Vec<String> {
    let chars: Vec<char> = command.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            cur.push(c);
            if c == '\\' && q == '"' && i + 1 < chars.len() {
                i += 1;
                cur.push(chars[i]);
            } else if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                cur.push(c);
                i += 1;
            }
            '\\' if i + 1 < chars.len() => {
                cur.push(c);
                i += 1;
                cur.push(chars[i]);
                i += 1;
            }
            '&' if i + 1 < chars.len() && chars[i + 1] == '&' => {
                out.push(std::mem::take(&mut cur));
                i += 2;
            }
            // Single `&` is a background/control separator like `;`, except
            // when part of a redirection (`>&`, `&>`).
            '&' if cur.ends_with('>') || (i + 1 < chars.len() && chars[i + 1] == '>') => {
                cur.push(c);
                i += 1;
            }
            '&' => {
                out.push(std::mem::take(&mut cur));
                i += 1;
            }
            '|' if i + 1 < chars.len() && chars[i + 1] == '|' => {
                out.push(std::mem::take(&mut cur));
                i += 2;
            }
            '|' | ';' | '\n' => {
                out.push(std::mem::take(&mut cur));
                i += 1;
            }
            _ => {
                cur.push(c);
                i += 1;
            }
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

fn tokens(seg: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in seg.split_whitespace() {
        let t = raw.trim_matches('"').trim_matches('\'').to_string();
        if !t.is_empty() {
            out.push(t);
        }
    }
    out
}

fn has_output_redirect(seg: &str) -> bool {
    // Any > outside quotes is treated conservatively as output redirection.
    let mut quote: Option<char> = None;
    let mut chars = seg.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == '\\' && q == '"' {
                    let _ = chars.next();
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                '\'' | '"' => quote = Some(c),
                '>' => return true,
                _ => {}
            },
        }
    }
    false
}

fn prog(tok: &str) -> &str {
    tok.rsplit('/').next().unwrap_or(tok)
}

fn is_env_assignment(tok: &str) -> bool {
    if tok.starts_with('-') {
        return false;
    }
    let Some((name, _)) = tok.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn classify_segment(raw: &str) -> RiskClass {
    let seg = raw.trim();
    if seg.is_empty() {
        return RiskClass::ReadOnly;
    }
    if has_output_redirect(seg) {
        return RiskClass::Writes;
    }
    let toks = tokens(seg);
    if toks.is_empty() {
        return RiskClass::ReadOnly;
    }
    // Any leading VAR=value environment assignment changes program behavior
    // (GIT_*, LD_*, DYLD_*, PAGER, EDITOR, *_PROXY, ...) -> at least Writes.
    if toks.first().is_some_and(|t| is_env_assignment(t)) {
        return RiskClass::Writes;
    }
    let p = prog(&toks[0]);
    let args: Vec<&str> = toks[1..].iter().map(|s| s.as_str()).collect();
    match p {
        // Wrappers hide the real program; fail upward to Writes.
        "env" | "command" | "exec" | "nohup" | "xargs" | "sudo" | "doas" | "time" | "nice"
        | "timeout" => RiskClass::Writes,
        "ls" | "cat" | "head" | "wc" | "echo" | "pwd" | "which" | "test" | "[" => {
            RiskClass::ReadOnly
        }
        "tail" => {
            if tail_writes(&args) {
                RiskClass::Writes
            } else {
                RiskClass::ReadOnly
            }
        }
        "grep" | "rg" => {
            if grep_like_writes(&args) {
                RiskClass::Writes
            } else {
                RiskClass::ReadOnly
            }
        }
        "jq" => {
            if jq_writes(&args) {
                RiskClass::Writes
            } else {
                RiskClass::ReadOnly
            }
        }
        "find" => {
            if find_writes(&args) {
                RiskClass::Writes
            } else {
                RiskClass::ReadOnly
            }
        }
        "tee" => RiskClass::Writes,
        "rm" | "mv" | "cp" | "mkdir" | "touch" | "chmod" | "chown" | "ln" => RiskClass::Writes,
        // sed is not in the read-only list; `sed -i` also writes in place.
        "sed" => RiskClass::Writes,
        "git" => classify_git(&args),
        "uh" => classify_uh(&args),
        "curl" | "wget" | "ssh" | "scp" | "rsync" | "nc" | "brew" | "apt" | "gh" => {
            RiskClass::Network
        }
        "docker" => match args.first().copied() {
            Some("pull") | Some("push") | Some("run") => RiskClass::Network,
            _ => RiskClass::Writes,
        },
        "npm" | "pnpm" | "yarn" => match args.first().copied() {
            Some("install") | Some("add") | Some("ci") | Some("update") | Some("publish") => {
                RiskClass::Network
            }
            Some("test") => RiskClass::Build,
            Some("run") => match args.get(1).copied() {
                Some("test") | Some("build") | Some("lint") => RiskClass::Build,
                _ => RiskClass::Writes,
            },
            _ => RiskClass::Writes,
        },
        "pip" => match args.first().copied() {
            Some("install") => RiskClass::Network,
            _ => RiskClass::Writes,
        },
        "python" | "python3" => {
            if args.len() >= 3 && args[0] == "-m" && args[1] == "pip" && args[2] == "install" {
                RiskClass::Network
            } else if args.len() >= 2 && args[0] == "-m" && matches!(args[1], "pytest" | "unittest")
            {
                RiskClass::Build
            } else {
                RiskClass::Writes
            }
        }
        "uv" => match (args.first().copied(), args.get(1).copied()) {
            (Some("pip"), Some("install")) | (Some("pip"), Some("sync")) | (Some("sync"), None) => {
                RiskClass::Network
            }
            _ => RiskClass::Writes,
        },
        "cargo" => match args.first().copied() {
            Some("install") | Some("fetch") | Some("update") | Some("publish") => {
                RiskClass::Network
            }
            Some("build") | Some("test") | Some("check") | Some("clippy") | Some("doc")
            | Some("bench") => RiskClass::Build,
            Some("fmt") => {
                if args.contains(&"--check") {
                    RiskClass::Build
                } else {
                    RiskClass::Writes
                }
            }
            _ => RiskClass::Writes,
        },
        "pytest" => RiskClass::Build,
        "go" => match args.first().copied() {
            Some("test") | Some("build") | Some("vet") => RiskClass::Build,
            _ => RiskClass::Writes,
        },
        "make" => match args.first().copied() {
            Some("test") | Some("check") | Some("build") => RiskClass::Build,
            _ => RiskClass::Writes,
        },
        "tsc" => {
            if args.iter().any(|a| *a == "--noEmit" || *a == "--noemit") {
                RiskClass::Build
            } else {
                RiskClass::Writes
            }
        }
        _ => RiskClass::Writes,
    }
}

/// Heuristic for "path looks outside cwd": absolute, home-relative or `..`.
fn looks_outside_cwd(path: &str) -> bool {
    let p = path.trim().trim_matches(['"', '\'']);
    if p.is_empty() {
        return true;
    }
    if p.starts_with('/') || p.starts_with('~') {
        return true;
    }
    p.split(['/', '\\']).any(|part| part == "..")
}

fn grep_like_writes(args: &[&str]) -> bool {
    for a in args {
        if *a == "--" {
            break;
        }
        if matches!(*a, "--pre" | "--pre-glob" | "--search-zip" | "--file")
            || a.starts_with("--pre=")
            || a.starts_with("--pre-glob=")
            || a.starts_with("--search-zip=")
            || a.starts_with("--file=")
        {
            return true;
        }
        // Short clusters like -z / -f (or combined -nzf) are denied.
        if a.starts_with('-')
            && !a.starts_with("--")
            && a.len() > 1
            && a[1..].chars().any(|c| c == 'z' || c == 'f')
        {
            return true;
        }
    }
    false
}

fn find_writes(args: &[&str]) -> bool {
    args.iter().any(|a| {
        matches!(
            *a,
            "-delete"
                | "-exec"
                | "-execdir"
                | "-ok"
                | "-okdir"
                | "-fprint"
                | "-fprint0"
                | "-fprintf"
                | "-fls"
        )
    })
}

fn tail_writes(args: &[&str]) -> bool {
    for a in args {
        if *a == "--" {
            break;
        }
        if *a == "--follow" || a.starts_with("--follow=") || *a == "--retry" {
            return true;
        }
        if a.starts_with('-')
            && !a.starts_with("--")
            && a.len() > 1
            && a[1..].chars().any(|c| c == 'f' || c == 'F')
        {
            return true;
        }
    }
    false
}

fn jq_writes(args: &[&str]) -> bool {
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i];
        if a == "--" {
            break;
        }
        if let Some(rest) = a
            .strip_prefix("--rawfile=")
            .or_else(|| a.strip_prefix("--slurpfile="))
        {
            let mut parts = rest.split_whitespace();
            let _var = parts.next();
            let path = parts.next().unwrap_or("");
            if looks_outside_cwd(path) {
                return true;
            }
            i += 1;
            continue;
        }
        if a == "--rawfile" || a == "--slurpfile" {
            let path = args.get(i + 2).copied().unwrap_or("");
            if looks_outside_cwd(path) {
                return true;
            }
            i += 3;
            continue;
        }
        if let Some(rest) = a.strip_prefix("--from-file=") {
            if looks_outside_cwd(rest) {
                return true;
            }
            i += 1;
            continue;
        }
        if a == "--from-file" || a == "-f" {
            let path = args.get(i + 1).copied().unwrap_or("");
            if looks_outside_cwd(path) {
                return true;
            }
            i += 2;
            continue;
        }
        if a.starts_with("-f") && !a.starts_with("--") && a.len() > 2 && looks_outside_cwd(&a[2..])
        {
            return true;
        }
        i += 1;
    }
    false
}

fn classify_git(args: &[&str]) -> RiskClass {
    // Deny config-driven/extension flags and option paths leading outside cwd.
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i];
        if a == "--" {
            break;
        }
        if a == "-C" || a == "--git-dir" || a == "--work-tree" {
            let val = args.get(i + 1).copied().unwrap_or("");
            if looks_outside_cwd(val) {
                return RiskClass::Writes;
            }
            i += 2;
            continue;
        }
        if let Some(rest) = a
            .strip_prefix("--git-dir=")
            .or_else(|| a.strip_prefix("--work-tree="))
        {
            if looks_outside_cwd(rest) {
                return RiskClass::Writes;
            }
            i += 1;
            continue;
        }
        if matches!(
            a,
            "-c" | "--config-env" | "--exec-path" | "--output" | "--ext-diff" | "--textconv" | "-o"
        ) || a.starts_with("--output")
            || a.starts_with("--config-env=")
            || a.starts_with("--exec-path=")
            || (a.starts_with("-o") && !a.starts_with("--"))
            || (a.starts_with("-c") && !a.starts_with("--"))
        {
            return RiskClass::Writes;
        }
        i += 1;
    }
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i];
        if a == "-C" || a == "-c" || a == "--git-dir" || a == "--work-tree" {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        break;
    }
    let Some(sub) = args.get(i).copied() else {
        return RiskClass::Writes;
    };
    let rest = &args[(i + 1).min(args.len())..];
    match sub {
        "status" | "log" | "diff" | "show" | "rev-parse" => RiskClass::ReadOnly,
        "ls-remote" => RiskClass::Network,
        "clone" | "fetch" | "pull" | "push" => RiskClass::Network,
        "submodule" => {
            if rest.first().copied() == Some("update") {
                RiskClass::Network
            } else {
                RiskClass::Writes
            }
        }
        "commit" | "merge" | "checkout" | "switch" | "reset" | "rebase" | "tag" | "stash" => {
            RiskClass::Writes
        }
        // `git branch -D` writes; other branch forms are not read-only here.
        "branch" => {
            let _ = rest;
            RiskClass::Writes
        }
        _ => RiskClass::Writes,
    }
}

fn classify_uh(args: &[&str]) -> RiskClass {
    let Some(sub) = args.first().copied() else {
        return RiskClass::Writes;
    };
    match sub {
        "version" | "status" | "doctor" | "capabilities" => RiskClass::ReadOnly,
        "trace" => RiskClass::ReadOnly,
        "update" => RiskClass::Network,
        "eval" => RiskClass::Build,
        "gap" => RiskClass::Writes,
        "attract" => {
            if args.contains(&"--dry-run") {
                RiskClass::ReadOnly
            } else {
                RiskClass::Writes
            }
        }
        "scout" => match args.get(1).copied() {
            Some("status") => RiskClass::ReadOnly,
            _ => RiskClass::Network, // live or --dry-run both use network + write logs
        },
        "bench" => match args.get(1).copied() {
            Some("list") | Some("report") | Some("history") => RiskClass::ReadOnly,
            _ => RiskClass::Writes,
        },
        "adopted" => match args.get(1).copied() {
            Some("check-manifest") | Some("smoke") => RiskClass::Build,
            Some("list") | Some("show") | Some("decide") => RiskClass::ReadOnly,
            _ => RiskClass::Writes,
        },
        "mind" => match args.get(1).copied() {
            Some("stats") | Some("gaps") | Some("list") | Some("show") | Some("query")
            | Some("candidates") | Some("proposals") => RiskClass::ReadOnly,
            _ => RiskClass::Writes,
        },
        _ => RiskClass::Writes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_table_and_footnotes() {
        use RiskClass::*;
        let cases: &[(&str, RiskClass)] = &[
            ("ls -la", ReadOnly),
            ("cat Cargo.toml", ReadOnly),
            ("head -n 5 f", ReadOnly),
            ("tail -n 5 f", ReadOnly),
            ("wc -l f", ReadOnly),
            ("grep foo bar", ReadOnly),
            ("rg needle src", ReadOnly),
            ("find . -name '*.rs'", ReadOnly),
            ("find . -delete", Writes),
            ("find . -exec rm {} +", Writes),
            ("git status", ReadOnly),
            ("git log --oneline -5", ReadOnly),
            ("git diff", ReadOnly),
            ("git show HEAD", ReadOnly),
            ("git rev-parse HEAD", ReadOnly),
            ("git ls-remote origin", Network),
            ("git clone https://x/y", Network),
            ("git fetch origin", Network),
            ("git pull", Network),
            ("git push origin main", Network),
            ("git submodule update --init", Network),
            ("git commit -m x", Writes),
            ("git merge x", Writes),
            ("git checkout x", Writes),
            ("git switch x", Writes),
            ("git reset --hard", Writes),
            ("git rebase main", Writes),
            ("git tag v1", Writes),
            ("git stash", Writes),
            ("git branch -D x", Writes),
            ("uh version", ReadOnly),
            ("uh status --json", ReadOnly),
            ("uh doctor", ReadOnly),
            ("uh capabilities", ReadOnly),
            ("uh mind stats", ReadOnly),
            ("uh mind gaps --json", ReadOnly),
            ("uh mind list", ReadOnly),
            ("uh mind show id", ReadOnly),
            ("uh mind query foo", ReadOnly),
            ("uh mind candidates", ReadOnly),
            ("uh mind proposals", ReadOnly),
            ("uh mind link a b addresses", Writes),
            ("uh mind confirm e1", Writes),
            ("uh mind reject e1", Writes),
            ("uh mind promote n1", Writes),
            ("uh mind archive n1", Writes),
            ("uh mind compact", Writes),
            ("uh gap something", Writes),
            ("uh attract --dry-run --json", ReadOnly),
            ("uh attract --json", Writes),
            ("uh scout status", ReadOnly),
            ("uh scout --dry-run", Network),
            ("uh scout --json", Network),
            ("uh trace --json", ReadOnly),
            ("uh update", Network),
            ("uh bench list", ReadOnly),
            ("uh bench report r1", ReadOnly),
            ("uh bench run p", Writes),
            ("juq .", Writes),
            ("jq .ok data.json", ReadOnly),
            ("echo hello", ReadOnly),
            ("pwd", ReadOnly),
            ("which cargo", ReadOnly),
            ("test -f Cargo.toml", ReadOnly),
            ("[ -f Cargo.toml ]", ReadOnly),
            ("cargo fmt --check", Build),
            ("cargo fmt", Writes),
            ("cargo clippy --all-targets -- -D warnings", Build),
            ("cargo build", Build),
            ("cargo test --locked", Build),
            ("cargo check", Build),
            ("cargo doc", Build),
            ("cargo bench", Build),
            ("cargo install foo", Network),
            ("cargo fetch", Network),
            ("cargo update", Network),
            ("cargo publish", Network),
            ("cargo run -- eval", Writes),
            ("npm test", Build),
            ("npm run test", Build),
            ("npm run build", Build),
            ("npm run lint", Build),
            ("npm install", Network),
            ("npm ci", Network),
            ("npm add x", Network),
            ("npm update", Network),
            ("npm publish", Network),
            ("pnpm install", Network),
            ("pnpm test", Build),
            ("yarn ci", Network),
            ("yarn run build", Build),
            ("pytest -q", Build),
            ("python3 -m pytest -q", Build),
            ("python -m unittest discover -v", Build),
            ("python3 -m http.server", Writes),
            ("pip install requests", Network),
            ("uv pip install x", Network),
            ("uv pip sync", Network),
            ("uv sync", Network),
            ("go test ./...", Build),
            ("go build", Build),
            ("go vet ./...", Build),
            ("make test", Build),
            ("make check", Build),
            ("make build", Build),
            ("make install", Writes),
            ("tsc --noEmit", Build),
            ("tsc", Writes),
            ("uh eval --json", Build),
            ("curl https://example.com", Network),
            ("wget x", Network),
            ("ssh host", Network),
            ("scp a b", Network),
            ("rsync -a a b", Network),
            ("nc host 80", Network),
            ("brew install x", Network),
            ("apt install x", Network),
            ("docker pull img", Network),
            ("docker push img", Network),
            ("docker run img", Network),
            ("docker ps", Writes),
            ("gh pr list", Network),
            ("rm -rf build", Writes),
            ("mv a b", Writes),
            ("cp a b", Writes),
            ("mkdir x", Writes),
            ("touch x", Writes),
            ("chmod +x x", Writes),
            ("chown a b", Writes),
            ("ln -s a b", Writes),
            ("sed -i '' s/a/b/ f", Writes),
            ("tee out.txt", Writes),
            ("echo hi > out.txt", Writes),
            ("echo hi >> out.txt", Writes),
            ("echo hi | tee out.txt", Writes),
            ("cargo test && cargo clippy", Build),
            ("cargo test && rm -rf target", Writes),
            ("cargo test && curl x", Network),
            ("ls | grep foo", ReadOnly),
            ("ls; pwd", ReadOnly),
            ("ls || pwd", ReadOnly),
            ("echo $(rm -rf x)", Writes),
            ("echo `whoami`", Writes),
            ("cargo test $(true)", Writes),
            ("cargo test && curl $(x)", Network),
            ("unknown-program --flag", Writes),
            ("FOO=1 cargo test", Writes),
            ("", ReadOnly),
            ("true", Writes),
        ];
        for (cmd, expected) in cases {
            assert_eq!(classify(cmd), *expected, "command={cmd}");
        }
        // effective only raises, never lowers; denied commands are refused.
        assert_eq!(effective_class("ls", Some("network")).unwrap(), Network);
        assert_eq!(
            effective_class("curl x", Some("read_only")).unwrap(),
            Network
        );
        assert_eq!(effective_class("rm -rf x", Some("build")).unwrap(), Writes);
        assert!(effective_class("rm -rf /", None).is_err());
        assert!(effective_class("sudo ls", None).is_err());
        assert!(effective_class("ls", Some("bogus")).is_err());
        assert_eq!(RiskClass::parse("read-only"), Some(ReadOnly));
        assert_eq!(RiskClass::parse("READ_ONLY"), Some(ReadOnly));
        assert!(classify("cargo test && cargo clippy") >= classify("cargo test"));
    }

    #[test]
    fn classify_fails_upward_on_unmodeled_shell_syntax_and_env_prefixes() {
        use RiskClass::*;
        for (cmd, expected) in [
            ("echo hi & touch /tmp/x", Writes),
            ("ls&touch x", Writes),
            ("cat <(curl -s https://example.com)", Writes),
            ("GIT_EXTERNAL_DIFF=/tmp/evil.sh git diff", Writes),
            ("LD_PRELOAD=/tmp/x.so ls", Writes),
            ("ls ( touch /tmp/x )", Writes),
            ("cat <<EOF", Writes),
            ("{ ls; touch x; }", Writes),
            ("env X=1 ls", Writes),
            ("xargs touch < list", Writes),
            ("command ls", Writes),
            ("exec ls", Writes),
            ("nohup ls", Writes),
            ("timeout 5 ls", Writes),
            ("echo 'unclosed", Writes),
            ("cat < input.txt", ReadOnly),
            ("ls >&2", Writes),
            ("echo hi & ls", ReadOnly),
        ] {
            assert_eq!(classify(cmd), expected, "command={cmd}");
        }
        assert!(classify("cat <(curl -s https://example.com)") >= Writes);
        assert!(classify("cargo test") >= Build);
        let continued = format!("echo hi {}{}ls", '\\', '\n');
        assert_eq!(classify(&continued), Writes);
    }

    #[test]
    fn classify_readonly_programs_allowlist_flags() {
        use RiskClass::*;
        for (cmd, expected) in [
            ("rg --pre=sh pattern .", Writes),
            ("rg --pre-glob '*.rs' foo .", Writes),
            ("rg -z foo", Writes),
            ("grep -f patterns file", Writes),
            ("grep --file=/tmp/patterns file", Writes),
            ("grep -n foo file", ReadOnly),
            ("rg -n --glob '*.rs' foo .", ReadOnly),
            ("find . -fprint /tmp/out", Writes),
            ("find . -fprint0 /tmp/out", Writes),
            ("find . -fprintf /tmp/out '%p'", Writes),
            ("find . -fls /tmp/out", Writes),
            ("find . -ok rm {} +", Writes),
            ("find . -okdir rm {} +", Writes),
            ("find . -name '*.rs'", ReadOnly),
            ("git -C /etc status", Writes),
            ("git -C sub status", ReadOnly),
            ("git --git-dir=/tmp/repo status", Writes),
            ("git --work-tree /tmp/wt status", Writes),
            ("git -c core.pager=evil status", Writes),
            ("git --config-env=core.pager=EVIL status", Writes),
            ("git --exec-path=/tmp status", Writes),
            ("git diff --output=/tmp/out", Writes),
            ("git log -o /tmp/out", Writes),
            ("git diff --ext-diff", Writes),
            ("git show --textconv HEAD", Writes),
            ("git log --oneline -5", ReadOnly),
            ("tail -f log", Writes),
            ("tail -F log", Writes),
            ("tail --follow=name log", Writes),
            ("tail -n 5 log", ReadOnly),
            ("jq --rawfile x /etc/passwd .", Writes),
            ("jq --slurpfile x /tmp/a .", Writes),
            ("jq -f /tmp/filter.jq .", Writes),
            ("jq -f local.jq .", ReadOnly),
            ("jq .ok data.json", ReadOnly),
            ("head -n 5 f", ReadOnly),
            ("cat -n f", ReadOnly),
            ("ls -la", ReadOnly),
            ("wc -l f", ReadOnly),
            ("echo -n hi", ReadOnly),
            ("pwd -P", ReadOnly),
            ("which -a cargo", ReadOnly),
            ("test -f x", ReadOnly),
            ("[ -f x ]", ReadOnly),
        ] {
            assert_eq!(classify(cmd), expected, "command={cmd}");
        }
        // Every item in the review's bypass list is at least Writes.
        for cmd in [
            "echo hi & touch /tmp/x",
            "cat <(curl -s https://example.com)",
            "GIT_EXTERNAL_DIFF=/tmp/evil.sh git diff",
            "LD_PRELOAD=/tmp/x.so ls",
            "rg --pre=sh pattern .",
            "find . -fprint /tmp/out",
            "git diff --output=/tmp/out",
            "ls ( touch /tmp/x )",
        ] {
            assert!(classify(cmd) >= Writes, "bypass command={cmd}");
        }
    }
    #[test]
    fn bypass_corpus_all_at_least_writes() {
        use RiskClass::*;
        let cases = [
            // All 8 review commands.
            "echo hi & touch /tmp/x",
            "cat <(curl -s https://example.com)",
            "GIT_EXTERNAL_DIFF=/tmp/evil.sh git diff",
            "LD_PRELOAD=/tmp/x.so ls",
            "rg --pre=sh pattern .",
            "find . -fprint /tmp/out",
            "git diff --output=/tmp/out",
            "ls ( touch /tmp/x )",
            // Variants.
            "ls&touch x",
            "cat <<EOF",
            "{ ls; touch x; }",
            "env X=1 ls",
            "xargs touch < list",
            "rg -z foo",
            "tail -f log",
            "git -C /etc status",
            "wget https://example.com",
            "echo hi & curl https://example.com",
            "rg --pre-glob '*.rs' foo .",
            "find . -fls /tmp/out",
            "git diff --ext-diff",
            "jq --rawfile vars /etc/passwd .",
            "head -n 1 <(wget -qO- https://example.com)",
        ];
        for cmd in cases {
            let class = classify(cmd);
            assert!(
                class >= Writes,
                "bypass command classified below Writes: {cmd} => {class:?}"
            );
        }
    }
}
