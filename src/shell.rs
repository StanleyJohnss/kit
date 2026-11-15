//! Splits shell command lines for `kit sessions` into simple commands, close enough to the
//! POSIX grammar to count programs and find the files a heredoc writes, and quotes words for a
//! shell. It runs nothing.

/// A word a POSIX shell reads back as `text`.
pub fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// `arg` as a shell reads it back, quoted only when it has to be. A word that starts with `=`,
/// `:` or another character outside `[A-Za-z0-9_./-]` is quoted too: zsh expands a leading
/// `=` into a program's path.
pub fn word(arg: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_./:=@%+,-".contains(c);
    let first = |c: char| c.is_ascii_alphanumeric() || "_./-".contains(c);
    let bare = arg.starts_with(first) && arg.chars().all(plain);
    if bare { arg.to_owned() } else { quote(arg) }
}

/// `quote` for bytes that need not be UTF-8: a word a POSIX shell reads back as `bytes`.
pub fn quote_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut word = vec![b'\''];
    for &byte in bytes {
        match byte {
            b'\'' => word.extend_from_slice(br"'\''"),
            _ => word.push(byte),
        }
    }
    word.push(b'\'');
    word
}

/// One simple command: a pipe, `&&`, `||`, `;`, `&`, a parenthesis or a newline ends it. An
/// array assignment's parentheses (`a=(x y)`) stay inside its word.
#[derive(Default)]
pub struct Simple {
    /// The words without quotes, redirections left out. A `$(...)` or backtick substitution
    /// stays inside its word as written.
    pub words: Vec<String>,
    /// The files of `>`, `>>` and `&>`.
    pub targets: Vec<String>,
    /// Whether it reads a heredoc (`<<`).
    pub heredoc: bool,
    /// The bodies of its heredocs, joined by newlines, without the delimiter lines.
    pub body: String,
    /// Whether a pipe (`|`, `|&`) feeds it the output of the command before it.
    pub piped: bool,
    /// Whether a lone `&` ends it, so it runs in the background.
    pub background: bool,
    /// Its redirections' operators, in order, each with where it stands among the words.
    pub redirects: Vec<Redirect>,
    /// The operator after it: `|`, `|&`, `||`, `&&`, `;` or `&`; empty at the end of the line.
    /// A parenthesis counts as none, and an operator right after `)` goes to the command before.
    pub end: String,
}

/// A redirection's operator as written, `>`, `2>>`, `2>&1`, `<<-` or `<<<`, before the word
/// at index `at` of the command's words.
pub struct Redirect {
    pub at: usize,
    pub op: String,
    /// Whether a word follows it (a file, a heredoc's delimiter, a here-string), unlike `2>&1`.
    pub target: bool,
}

/// What the next word is.
#[derive(Clone, Copy, PartialEq)]
enum Next {
    Word,
    Target,
    Delimiter,
    Skip,
}

struct Parser {
    chars: Vec<char>,
    at: usize,
    commands: Vec<Simple>,
    current: Simple,
    word: String,
    started: bool,
    next: Next,
    /// The heredocs the line opened: the index of the command that reads each, and its delimiter.
    heredocs: Vec<(usize, String)>,
    /// Whether a quote, a backtick or a parenthesis is left open.
    open: bool,
}

/// The simple commands of a shell line, in order. A heredoc's body goes to `body` of the command
/// that reads it, not into the commands.
pub fn split(line: &str) -> Vec<Simple> {
    parse(line).0
}

/// `split`, and None when the line leaves a quote, a backtick or a parenthesis open.
pub fn split_closed(line: &str) -> Option<Vec<Simple>> {
    let (commands, open) = parse(line);
    (!open).then_some(commands)
}

fn parse(line: &str) -> (Vec<Simple>, bool) {
    let mut parser = Parser {
        chars: line.chars().collect(),
        at: 0,
        commands: Vec::new(),
        current: Simple::default(),
        word: String::new(),
        started: false,
        next: Next::Word,
        heredocs: Vec::new(),
        open: false,
    };
    while let Some(c) = parser.take() {
        parser.step(c);
    }
    parser.end_command("");
    (parser.commands, parser.open)
}

impl Parser {
    fn take(&mut self) -> Option<char> {
        let c = self.chars.get(self.at).copied();
        self.at += 1;
        c
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn push(&mut self, c: char) {
        self.word.push(c);
        self.started = true;
    }

    fn step(&mut self, c: char) {
        match c {
            ' ' | '\t' | '\r' => self.end_word(),
            '\n' => {
                self.end_command(";");
                self.skip_heredocs();
            }
            '#' if !self.started => {
                while self.peek().is_some_and(|c| c != '\n') {
                    self.at += 1;
                }
            }
            '\'' => {
                self.started = true;
                while let Some(c) = self.take().filter(|&c| c != '\'') {
                    self.word.push(c);
                }
                self.closed('\'');
            }
            '"' => {
                self.started = true;
                while let Some(c) = self.take().filter(|&c| c != '"') {
                    match (c, self.peek()) {
                        ('\\', Some(next @ ('"' | '\\' | '$' | '`'))) => {
                            self.at += 1;
                            self.word.push(next);
                        }
                        ('$', Some('(')) | ('`', _) => self.substitution(c),
                        _ => self.word.push(c),
                    }
                }
                self.closed('"');
            }
            '\\' => match self.take() {
                Some('\n') | None => {}
                Some(next) => self.push(next),
            },
            '$' if self.peek() == Some('(') => self.substitution(c),
            '`' => self.substitution(c),
            '<' => {
                let start = self.at - 1;
                let fd = self.end_redirect_word();
                match (self.peek(), self.chars.get(self.at + 1)) {
                    (Some('<'), Some('<')) => {
                        self.at += 2;
                        self.next = Next::Skip;
                    }
                    (Some('<'), _) => {
                        self.at += 1;
                        if self.peek() == Some('-') {
                            self.at += 1;
                        }
                        self.current.heredoc = true;
                        self.next = Next::Delimiter;
                    }
                    (Some('('), _) => return self.substitution(c),
                    _ => self.next = Next::Skip,
                }
                self.redirected(fd, start, true);
            }
            '>' => {
                let start = self.at - 1;
                let fd = self.end_redirect_word();
                if self.peek() == Some('(') {
                    return self.substitution(c);
                }
                if matches!(self.peek(), Some('>' | '|')) {
                    self.at += 1;
                }
                let target = self.redirect();
                self.redirected(fd, start, target);
            }
            '&' if self.peek() == Some('>') => {
                let start = self.at - 1;
                self.end_word();
                self.at += 1;
                if self.peek() == Some('>') {
                    self.at += 1;
                }
                self.next = Next::Target;
                self.redirected(String::new(), start, true);
            }
            '|' => {
                let pipe = self.peek() != Some('|');
                let op = match self.peek() {
                    Some('|') => "||",
                    Some('&') => "|&",
                    _ => "|",
                };
                if matches!(self.peek(), Some('|' | '&')) {
                    self.at += 1;
                }
                self.end_command(op);
                self.current.piped = pipe;
            }
            '&' if self.peek() == Some('&') => {
                self.at += 1;
                self.end_command("&&");
            }
            '(' if self.started && self.word.ends_with('=') => {
                self.at -= 1;
                self.parens();
            }
            // An arithmetic command, `(( n > 5 ))` or `for ((…))`, holds no redirection.
            '(' if !self.started && self.arithmetic() => {
                self.at -= 1;
                self.parens();
                self.word.clear();
                self.started = false;
            }
            // A lone `&`, not one of `&&`, starts the command in the background; after `( … )`
            // the current command is empty, so the group's last command is marked.
            '&' if self.peek() != Some('&')
                && self.chars.get(self.at.wrapping_sub(2)) != Some(&'&') =>
            {
                self.end_word();
                let c = &self.current;
                if c.words.is_empty() && c.targets.is_empty() && !c.heredoc {
                    if let Some(last) = self.commands.last_mut() {
                        last.background = true;
                    }
                } else {
                    self.current.background = true;
                }
                self.end_command("&");
            }
            '&' => self.end_command("&"),
            ';' => self.end_command(";"),
            '(' | ')' => self.end_command(""),
            c => self.push(c),
        }
    }

    /// Whether the `(` just taken and the next one open an arithmetic command: the inner one
    /// closes right before the outer one, `(( … ))`. In `((cmd) > f)` it does not, so those are
    /// two subshells.
    fn arithmetic(&self) -> bool {
        if self.peek() != Some('(') {
            return false;
        }
        let mut depth = 1;
        for (at, &c) in self.chars.iter().enumerate().skip(self.at) {
            match c {
                '(' => depth += 1,
                ')' if depth == 2 => return self.chars.get(at + 1) == Some(&')'),
                ')' => depth -= 1,
                _ => {}
            }
        }
        false
    }

    /// After `>`: `>&2` and `>&-` duplicate a descriptor, anything else names a file, the
    /// target. Returns whether a target follows.
    fn redirect(&mut self) -> bool {
        if self.peek() == Some('&') {
            self.at += 1;
            let start = self.at;
            while self.peek().is_some_and(|c| c.is_ascii_digit() || c == '-') {
                self.at += 1;
            }
            if self.at > start {
                return false;
            }
        }
        self.next = Next::Target;
        true
    }

    /// Records the redirection whose operator runs from `start` to the current character,
    /// after the descriptor number `fd`.
    fn redirected(&mut self, fd: String, start: usize, target: bool) {
        let end = self.at.min(self.chars.len());
        let op = fd + &self.chars[start..end].iter().collect::<String>();
        let at = self.current.words.len();
        self.current.redirects.push(Redirect { at, op, target });
    }

    /// Ends the word before a redirection; a descriptor number such as the `2` of `2>` is
    /// dropped from the words and returned.
    fn end_redirect_word(&mut self) -> String {
        if self.started && self.word.chars().all(|c| c.is_ascii_digit()) {
            self.started = false;
            std::mem::take(&mut self.word)
        } else {
            self.end_word();
            String::new()
        }
    }

    /// Marks the line open unless the character just taken is `close`.
    fn closed(&mut self, close: char) {
        if self.at > self.chars.len() || self.chars[self.at - 1] != close {
            self.open = true;
        }
    }

    /// Copies a `$(...)`, `<(...)`, `>(...)` or backtick substitution into the word as written.
    fn substitution(&mut self, open: char) {
        self.push(open);
        if open == '`' {
            while let Some(c) = self.take() {
                self.word.push(c);
                if c == '`' {
                    break;
                }
            }
            return self.closed('`');
        }
        self.parens();
    }

    /// Copies the parentheses that open at the next character, and what they hold, into the
    /// word. Only parentheses are counted, so an apostrophe in a heredoc inside does no harm.
    fn parens(&mut self) {
        self.started = true;
        let mut depth = 0;
        while let Some(c) = self.take() {
            self.word.push(c);
            match c {
                '(' => depth += 1,
                ')' if depth == 1 => break,
                ')' => depth -= 1,
                _ => {}
            }
        }
        self.closed(')');
    }

    fn end_word(&mut self) {
        if !self.started {
            return;
        }
        let word = std::mem::take(&mut self.word);
        match self.next {
            Next::Word => self.current.words.push(word),
            Next::Target => self.current.targets.push(word),
            Next::Delimiter => self.heredocs.push((self.commands.len(), word)),
            Next::Skip => {}
        }
        self.next = Next::Word;
        self.started = false;
    }

    /// Ends the current command, `op` the operator after it.
    fn end_command(&mut self, op: &str) {
        self.end_word();
        let mut current = std::mem::take(&mut self.current);
        if !current.words.is_empty() || !current.targets.is_empty() || current.heredoc {
            current.end = op.to_owned();
            self.commands.push(current);
        } else {
            // A newline after `|` continues the pipe.
            self.current.piped = current.piped;
            // An operator after `)` follows the group's last command.
            if let Some(last) = self.commands.last_mut().filter(|last| last.end.is_empty()) {
                last.end = op.to_owned();
            }
        }
    }

    /// Reads the bodies of the heredocs the line opened, each up to its delimiter line, into the
    /// commands that read them.
    fn skip_heredocs(&mut self) {
        for (command, delimiter) in std::mem::take(&mut self.heredocs) {
            let mut body = String::new();
            while self.at < self.chars.len() {
                let end = self.chars[self.at..].iter().position(|&c| c == '\n');
                let end = end.map_or(self.chars.len(), |end| self.at + end);
                let line = self.chars[self.at..end].iter().collect::<String>();
                self.at = end + 1;
                if line.trim() == delimiter {
                    break;
                }
                body.push_str(&line);
                body.push('\n');
            }
            if let Some(command) = self.commands.get_mut(command) {
                command.body.push_str(&body);
            }
        }
    }
}

/// The program of a simple command, and its subcommand: the next word when it is a bare
/// lowercase word (`git diff`, `tea api`). Assignments (`A=1`), `sudo`, `env`, `time`,
/// `nohup`, `exec`, `command`, `nice`, `timeout DURATION` with their options and the options'
/// values, and the shell's keywords before it are passed over, and so are git's `-C DIR` and
/// `-c NAME=VALUE` after it. `command -v X` is `command`. `cd`, `pushd`, `popd` and keywords
/// that end a block or open a loop are not counted: None.
pub fn program(words: &[String]) -> Option<(String, Option<String>)> {
    let (_, program, sub) = locate(words)?;
    Some((program, sub))
}

/// The index of the program's word in a simple command's words (see `program`).
pub fn program_at(words: &[String]) -> Option<usize> {
    locate(words).map(|(at, ..)| at)
}

fn locate(words: &[String]) -> Option<(usize, String, Option<String>)> {
    let mut at = 0;
    let next = |at: &mut usize| {
        let word = words.get(*at)?;
        *at += 1;
        Some(word.as_str())
    };
    let (start, program) = loop {
        let start = at;
        let word = next(&mut at)?;
        let assignment = word.split_once('=').is_some_and(|(name, _)| {
            name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
        match word {
            _ if assignment => {}
            "sudo" | "env" | "time" | "nohup" | "exec" | "command" | "nice" | "timeout" | "!"
            | "{" | "if" | "then" | "else" | "elif" | "while" | "until" | "do" => {
                while let Some(option) =
                    words.get(at).map(String::as_str).filter(|w| w.starts_with('-'))
                {
                    at += 1;
                    let letters = option.strip_prefix('-').filter(|rest| !rest.starts_with('-'));
                    if word == "command" && letters.is_some_and(|rest| rest.contains(['v', 'V'])) {
                        return Some((start, "command".to_owned(), None));
                    }
                    if takes_value(word, option) {
                        at += 1;
                    }
                }
                if word == "timeout" {
                    at += 1;
                }
            }
            "cd" | "pushd" | "popd" | "}" | "fi" | "done" | "esac" | "for" | "case" | "in"
            | "select" | "function" => return None,
            _ => break (start, word),
        }
    };
    let program = program.rsplit('/').find(|part| !part.is_empty()).unwrap_or(program);
    while program == "git" && words.get(at).is_some_and(|w| matches!(w.as_str(), "-C" | "-c")) {
        at += 2;
    }
    let sub = words.get(at).map(String::as_str).filter(|word| {
        word.len() <= 32
            && word.starts_with(|c: char| c.is_ascii_lowercase())
            && word
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_:".contains(c))
    });
    Some((start, program.to_owned(), sub.map(str::to_owned)))
}

/// Whether a wrapper's option takes the next word as its value: `sudo -u USER`, or a group of
/// letters whose first valued letter is the last one, `sudo -nu USER`. A valued letter before
/// the end takes the rest of the group, as in `nice -n10`.
fn takes_value(wrapper: &str, option: &str) -> bool {
    let valued = valued(wrapper);
    if valued.contains(&option) {
        return true;
    }
    let Some(letters) = option.strip_prefix('-').filter(|rest| !rest.starts_with('-')) else {
        return false;
    };
    let mut letters = letters.char_indices();
    let first = letters.find(|&(_, c)| valued.contains(&format!("-{c}").as_str()));
    first.is_some_and(|(at, c)| at + c.len_utf8() == option.len() - 1)
}

/// A wrapper's options that take the next word as their value: `env -u NAME`, `nice -n 10`.
fn valued(wrapper: &str) -> &'static [&'static str] {
    match wrapper {
        "env" => &["-u", "--unset", "-C", "--chdir", "-S", "--split-string"],
        "sudo" => {
            &["-u", "--user", "-g", "--group", "-U", "-C", "-D", "-R", "-p", "-r", "-t", "-T"]
        }
        "nice" => &["-n", "--adjustment"],
        "timeout" => &["-s", "--signal", "-k", "--kill-after"],
        "time" => &["-f", "--format", "-o", "--output"],
        "exec" => &["-a"],
        _ => &[],
    }
}
