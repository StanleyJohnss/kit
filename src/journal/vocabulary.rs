//! The closed vocabulary compiled into kit for foreign-command and foreign-stderr skeletons.
//! Every skeleton word (outside numeric counts/lengths) comes strictly from these `&'static str`
//! constants or kit's own subcommand tree, so no slice of a foreign command or foreign stderr can
//! ever reach a journal entry.

/// What stands for every run of words outside the vocabulary.
pub const GAP: &str = "…";

/// The operators between commands (`|`, `|&`, `||`, `&&`, `;`, `&`) and the redirections
/// (`>`, `>>`, `<`, `<<`, `<<<`, `>&`, `<&`, `&>`), longest first: as written, as shown, and
/// whether it is a redirection, whose next word is its target. A redirection is shown without
/// a file descriptor or a target: `2>>` is `>>`, `&>>` is `&>`, `>|` is `>`, `<>` is `<`, `<<-`
/// is `<<`; `;;`, `;&` and `;;&` are `;`.
pub const SYNTAX: [(&str, &str, bool); 21] = [
    ("<<<", "<<<", true),
    ("<<-", "<<", true),
    ("&>>", "&>", true),
    (";;&", ";", false),
    ("<<", "<<", true),
    ("<&", "<&", true),
    ("<>", "<", true),
    (">>", ">>", true),
    (">&", ">&", true),
    (">|", ">", true),
    ("&>", "&>", true),
    ("||", "||", false),
    ("|&", "|&", false),
    ("&&", "&&", false),
    (";;", ";", false),
    (";&", ";", false),
    ("<", "<", true),
    (">", ">", true),
    ("|", "|", false),
    ("&", "&", false),
    (";", ";", false),
];

/// The shell keywords kept where a command starts. After `for` the words up to the next
/// operator are its variable and list, all `…`.
pub const KEYWORDS: [&str; 10] =
    ["until", "while", "for", "do", "done", "if", "then", "else", "fi", "!"];

/// The programs a skeleton names, public and generic tools only: a word in a command's program
/// place whose basename is one of these is shown as it.
#[rustfmt::skip]
pub const PROGRAMS: &[&str] = &[
    // Shells and builtins.
    "sh", "bash", "zsh", "cd", "pwd", "echo", "printf", "export", "source", ".", ":", "eval",
    "exec", "set", "unset", "shift", "true", "false", "exit", "return", "break", "continue", "read",
    "test", "[", "type", "which", "command", "env", "sudo", "time", "timeout", "gtimeout", "nohup",
    "nice", "wait", "kill", "trap", "umask", "local", "declare", "pushd", "popd",
    // Files and coreutils.
    "ls", "cat", "head", "tail", "cp", "mv", "rm", "mkdir", "rmdir", "touch", "ln", "chmod",
    "chown", "stat", "du", "df", "wc", "sort", "uniq", "cut", "tr", "tee", "paste", "comm", "fold",
    "nl", "od", "xxd", "seq", "date", "sleep", "basename", "dirname", "realpath", "readlink",
    "mktemp", "md5sum", "sha1sum", "sha256sum", "shasum", "base64", "install", "id", "whoami",
    "hostname", "uname", "nproc", "file", "strings", "column", "xargs", "find", "mdfind", "tree",
    "watch",
    // Text.
    "grep", "rg", "sed", "awk", "perl", "jq", "yq", "diff", "cmp", "patch", "vi", "vim", "bc",
    "expect",
    // Archives.
    "tar", "gzip", "gunzip", "zip", "unzip", "xz", "zstd",
    // Processes.
    "ps", "pgrep", "pkill", "top", "lsof", "killall", "tmux",
    // Network.
    "curl", "wget", "ssh", "scp", "rsync", "nc", "ping", "dig", "traceroute", "ip", "openssl",
    "ssh-keygen", "ssh-add", "ssh-keyscan", "whois",
    // Version control and forges.
    "git", "tea", "gh",
    // Build and packages.
    "make", "cmake", "cargo", "rustc", "rustup", "rustfmt", "npm", "npx", "pnpm", "yarn", "bun",
    "deno", "node", "nodejs", "tsc", "vite", "vitest", "jest", "eslint", "prettier", "playwright",
    "uv", "uvx", "pip", "pip3", "pipx", "python", "python2", "python3", "pytest", "ruff", "ruby",
    "go", "java", "swift", "xcodebuild", "xcrun", "clang", "gcc", "brew", "apt", "apt-get", "dpkg",
    "php",
    // Containers and infrastructure.
    "docker", "docker-compose", "kubectl", "terraform", "ansible", "ansible-playbook",
    // Services.
    "systemctl", "journalctl", "launchctl", "crontab",
    // Databases.
    "psql", "pg_dump", "mysql", "mysqldump", "sqlite3", "redis-cli",
    // Media.
    "ffmpeg", "ffprobe", "magick", "convert", "sips",
    // macOS.
    "open", "pbcopy", "pbpaste", "osascript", "defaults", "sw_vers", "sysctl", "scutil", "ioreg",
    // Agents.
    "kit", "claude", "codex", "opencode",
];

/// The programs that run the command after their own options and values, so the word after
/// those is a program again: `timeout 60 cargo test`, `sudo -u root git push`.
pub const WRAPPERS: &[&str] =
    &["sudo", "env", "time", "timeout", "gtimeout", "nohup", "nice", "exec", "command", "xargs"];

/// The programs whose next word a skeleton shows when it is one of their subcommands here.
#[rustfmt::skip]
pub const SUBCOMMANDS: &[(&str, &[&str])] = &[
    (
        "git",
        &[
            "add", "am", "apply", "archive", "bisect", "blame", "branch", "cat-file",
            "check-ignore", "checkout", "cherry-pick", "clean", "clone", "commit", "config",
            "describe", "diff", "fetch", "for-each-ref", "format-patch", "gc", "grep",
            "hash-object", "init", "log", "ls-files", "ls-remote", "ls-tree", "merge",
            "merge-base", "merge-tree", "mv", "notes", "pull", "push", "range-diff", "read-tree",
            "rebase", "reflog", "remote", "reset", "restore", "rev-list", "rev-parse", "revert",
            "rm", "shortlog", "show", "show-ref", "sparse-checkout", "stash", "status",
            "submodule", "switch", "symbolic-ref", "tag", "update-index", "update-ref",
            "worktree", "write-tree",
        ],
    ),
    (
        "cargo",
        &[
            "add", "bench", "build", "check", "clean", "clippy", "doc", "fetch", "fix", "fmt",
            "init", "install", "metadata", "new", "package", "publish", "remove", "run", "test",
            "tree", "uninstall", "update", "vendor",
        ],
    ),
    (
        "npm",
        &[
            "audit", "cache", "ci", "config", "exec", "init", "install", "i", "link", "list", "ls",
            "outdated", "pack", "prune", "publish", "rebuild", "run", "start", "test", "uninstall",
            "update", "version", "view",
        ],
    ),
    (
        "pnpm",
        &[
            "add", "audit", "build", "dlx", "exec", "i", "install", "list", "ls", "outdated",
            "prune", "publish", "rebuild", "remove", "rm", "run", "start", "test", "update", "why",
        ],
    ),
    (
        "yarn",
        &[
            "add", "audit", "build", "cache", "dlx", "exec", "info", "install", "list", "remove",
            "run", "start", "test", "upgrade", "why", "workspace", "workspaces",
        ],
    ),
    (
        "uv",
        &[
            "add", "build", "cache", "export", "init", "lock", "pip", "publish", "python", "remove",
            "run", "sync", "tool", "tree", "venv",
        ],
    ),
    (
        "docker",
        &[
            "build", "buildx", "compose", "container", "context", "cp", "desktop", "exec", "image",
            "images", "info", "inspect", "kill", "load", "login", "logout", "logs", "network", "ps",
            "pull", "push", "restart", "rm", "rmi", "run", "save", "start", "stats", "stop",
            "system", "tag", "top", "version", "volume",
        ],
    ),
    (
        "kubectl",
        &[
            "apply", "auth", "config", "cp", "create", "delete", "describe", "diff", "edit", "exec",
            "explain", "get", "label", "logs", "patch", "port-forward", "rollout", "run", "scale",
            "top", "version",
        ],
    ),
    (
        "tea",
        &[
            "api", "branches", "clone", "comment", "issue", "issues", "labels", "login", "logins",
            "milestones", "notifications", "open", "pr", "pulls", "release", "releases", "repo",
            "repos", "times", "whoami",
        ],
    ),
    (
        "gh",
        &[
            "api", "auth", "browse", "cache", "config", "gist", "issue", "label", "pr", "release",
            "repo", "run", "search", "secret", "status", "workflow",
        ],
    ),
    (
        "brew",
        &[
            "cleanup", "config", "deps", "doctor", "info", "install", "leaves", "list", "ls",
            "outdated", "reinstall", "search", "services", "tap", "uninstall", "update", "upgrade",
            "uses",
        ],
    ),
    (
        "make",
        &[
            "all", "build", "check", "clean", "dist", "docs", "fmt", "format", "help", "install",
            "lint", "release", "run", "test",
        ],
    ),
    (
        "systemctl",
        &[
            "cat", "daemon-reload", "disable", "enable", "is-active", "is-enabled", "is-failed",
            "list-timers", "list-units", "reload", "restart", "show", "start", "status", "stop",
        ],
    ),
];

/// Generic diagnostic words kept in a foreign stderr skeleton (matched case-insensitively and
/// emitted as these lowercase constants, alongside `PROGRAMS`). Everything else becomes `…`.
#[rustfmt::skip]
pub const STDERR_WORDS: &[&str] = &[
    // Severity and outcome.
    "error", "fatal", "warning", "failed", "failure", "panic", "panicked", "exception",
    "traceback", "aborted", "killed", "terminated", "stopped", "exited", "exit", "status", "code",
    "signal", "timeout", "timed", "out",
    // OS and filesystem errors.
    "no", "such", "file", "or", "directory", "not", "found", "permission", "denied", "operation",
    "permitted", "exists", "is", "a", "read-only", "broken", "pipe", "space", "left", "on",
    "device", "too", "many", "open", "files", "busy", "invalid", "argument", "illegal", "bad",
    "descriptor", "exec", "format", "cannot", "allocate", "memory", "unreadable", "symlink",
    // Network, TLS, SSH and HTTP.
    "connection", "refused", "reset", "closed", "unreachable", "network", "host", "route",
    "resolve", "hostname", "dns", "proxy", "tls", "ssl", "certificate", "handshake", "eof",
    "unauthorized", "forbidden", "gateway", "unavailable", "conflict", "rate", "limit", "redirect",
    // Auth, git, containers, databases and formats.
    "authentication", "publickey", "password", "required", "lock", "locked", "index", "merge",
    "rebase", "branch", "remote", "origin", "push", "pull", "fetch", "checkout", "worktree",
    "pathspec", "detached", "head", "dirty", "untracked", "repository", "container", "image",
    "daemon", "socket", "database", "role", "relation", "syntax", "unknown", "unexpected",
    "missing", "empty", "unsupported", "corrupt", "truncated", "overflow", "json", "toml",
    "utf-8", "encoding", "decoding", "stream", "frame", "codec",
];
