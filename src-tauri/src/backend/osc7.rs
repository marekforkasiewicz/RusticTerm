// OSC 7 cwd reporting (T8, 0.6.0) — pure module: parser, shell probe
// watcher and rc snippets. No I/O, no deps beyond std. T9 wires these into
// ssh.rs (parser consumes PTY output; watcher runs once after shell start);
// T11 turns parsed paths into panel cds.
//
// Wire format (spec §2): ESC ] 7 ; file://<percent-encoded PWD> (BEL | ESC \)

/// Where the OSC 7 scanner sits relative to escape-sequence structure.
#[derive(PartialEq, Clone, Copy)]
enum ScanState {
    /// Not inside any escape sequence.
    Ground,
    /// Saw ESC; the next byte decides (']' opens an OSC sequence).
    Esc,
    /// Inside `ESC ] …`: reading the command digit (only '7' is acted on).
    Intro,
    /// Inside an OSC 7 sequence: collecting the payload.
    Payload,
    /// Saw ESC inside a payload: the next byte must be '\' (ST terminator).
    PayloadEsc,
    /// Inside a non-OSC-7 sequence (OSC 0/2 titles, …): skip to terminator.
    Skip,
    /// Saw ESC inside a skipped sequence.
    SkipEsc,
}

/// Bytes accepted for one OSC 7 payload. Longer = desync/malformed stream:
/// drop the sequence and resync (no panic, no unbounded buffer).
const OSC7_MAX_PAYLOAD: usize = 4096;

/// Marker prefix of the probe's answer line (also part of probe_line()).
const PROBE_MARKER: &str = "RUSTICTERM_PROBE:";

/// Stateful OSC 7 scanner. Feed terminal output in arbitrary chunks; when a
/// complete `ESC ] 7 ; file://<pct-encoded> (BEL|ESC \)` sequence finishes,
/// `feed` returns the percent-decoded ABSOLUTE path.
pub struct Osc7Parser {
    state: ScanState,
    payload: Vec<u8>,
}

impl Osc7Parser {
    pub fn new() -> Self {
        Osc7Parser {
            state: ScanState::Ground,
            payload: Vec::new(),
        }
    }

    /// Feed terminal output; returns the path of the FIRST complete OSC 7
    /// sequence inside `data` (None when there is none). Sequences split
    /// across chunks are handled; the scanner state stays consistent for the
    /// next call. If one chunk completes several sequences only the first is
    /// reported — the shell emits one per prompt, and a later prompt
    /// re-emits, so nothing is lost in practice.
    pub fn feed(&mut self, data: &[u8]) -> Option<String> {
        let mut found = None;
        for &b in data {
            match self.state {
                ScanState::Ground => {
                    if b == 0x1b {
                        self.state = ScanState::Esc;
                    }
                }
                ScanState::Esc => {
                    self.state = if b == b']' {
                        ScanState::Intro
                    } else {
                        ScanState::Ground
                    };
                }
                ScanState::Intro => {
                    if b == b'7' {
                        self.payload.clear();
                        self.state = ScanState::Payload;
                    } else {
                        self.state = ScanState::Skip;
                    }
                }
                ScanState::Payload => {
                    if b == 0x07 {
                        // BEL terminator.
                        if found.is_none() {
                            found = parse_osc7_payload(&self.payload);
                        }
                        self.state = ScanState::Ground;
                    } else if b == 0x1b {
                        self.state = ScanState::PayloadEsc;
                    } else if self.payload.len() >= OSC7_MAX_PAYLOAD {
                        self.state = ScanState::Ground; // oversized: resync, drop
                    } else {
                        self.payload.push(b);
                    }
                }
                ScanState::PayloadEsc => {
                    if b == b'\\' {
                        if found.is_none() {
                            found = parse_osc7_payload(&self.payload);
                        }
                        self.state = ScanState::Ground;
                    } else {
                        self.state = ScanState::Ground; // malformed: drop
                    }
                }
                ScanState::Skip => {
                    // Swallow the non-OSC-7 sequence to its terminator.
                    if b == 0x1b {
                        self.state = ScanState::SkipEsc;
                    } else if b == 0x07 {
                        self.state = ScanState::Ground;
                    }
                }
                ScanState::SkipEsc => {
                    // '\' completes ST; anything else: malformed, drop.
                    self.state = ScanState::Ground;
                }
            }
        }
        found
    }
}

impl Default for Osc7Parser {
    fn default() -> Self {
        Self::new()
    }
}

fn hexval(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Turn one OSC 7 payload (`file://<pct-encoded path>`, scheme optional)
/// into an absolute path: strip scheme + authority, percent-decode, require
/// a leading '/'. Invalid UTF-8 or a relative result -> None.
fn parse_osc7_payload(payload: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(payload).ok()?;
    // The scanner collects everything after the command digit, so the
    // payload carries the OSC parameter separator: ";file://…".
    let s = s.strip_prefix(';').unwrap_or(s);
    let rest = s.strip_prefix("file://").unwrap_or(s);
    // `file://<authority>/<path>`: when the remainder does not start with
    // '/', skip the authority (file://localhost/home/x -> /home/x;
    // file:///home/x already starts with '/'). No '/' anywhere -> no path.
    let rest = if rest.starts_with('/') {
        rest
    } else {
        &rest[rest.find('/')?..]
    };
    // Percent-decode (%XX -> byte); invalid escapes pass through literally.
    let bytes = rest.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hexval(bytes[i + 1]), hexval(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let decoded = String::from_utf8(out).ok()?;
    if decoded.starts_with('/') {
        Some(decoded)
    } else {
        None
    }
}

/// Which shell answered the probe (T9 uses it to pick the rc snippet).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum ShellKind {
    Bash,
    Zsh,
    Fish,
}

/// Shell-detection command (0.6.1): runs through an `exec` request on its OWN
/// channel, never typed into the user's terminal. sshd starts the login shell
/// with `-c`, so its version variable is set; unset ones expand to empty.
/// Hosts without a POSIX-like shell (RouterOS, switches, cmd.exe) just answer
/// with an error and get no hook.
pub fn probe_line() -> &'static str {
    "printf 'RUSTICTERM_PROBE:%s|%s|%s\\n' \"$BASH_VERSION\" \"$ZSH_VERSION\" \"$FISH_VERSION\""
}

/// Find the probe's answer in the exec channel's output (rc files may print
/// around it). None = no hookable shell.
pub fn parse_probe_answer(out: &[u8]) -> Option<ShellKind> {
    out.split(|b| *b == b'\n').find_map(|line| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let pos = line
            .windows(PROBE_MARKER.len())
            .position(|w| w == PROBE_MARKER.as_bytes())?;
        detect_shell(&line[pos + PROBE_MARKER.len()..])
    })
}

/// Parse the answer fields (`<bash>|<zsh>|<fish>` after the marker). The
/// FIRST non-empty field decides positionally: field 1 -> Bash, 2 -> Zsh,
/// 3+ -> Fish (both earlier version variables were empty). All empty ->
/// None (plain sh). Positional mapping is exact for the pinned probe line;
/// fields past 3 also tolerate the extra-pipe fish shape the plan documents.
fn detect_shell(fields: &[u8]) -> Option<ShellKind> {
    let s = std::str::from_utf8(fields).ok()?;
    for (i, part) in s.split('|').enumerate() {
        if !part.is_empty() {
            // Sanity gate: a version field starts with a digit (bash
            // `5.2.37(1)-release`, zsh `5.8`, fish `3.7.1`). The probe echo's
            // `%s` placeholder must never fake a verdict if the echo line
            // ever slips past the suffix match.
            if !part.as_bytes()[0].is_ascii_digit() {
                return None;
            }
            return Some(match i {
                0 => ShellKind::Bash,
                1 => ShellKind::Zsh,
                _ => ShellKind::Fish,
            });
        }
    }
    None
}

// The snippets are typed into the live shell, so each one is a SINGLE line
// (one echo, one history entry at most) with a leading space (skipped by
// HISTCONTROL=ignorespace/ignoreboth, HIST_IGNORE_SPACE and fish). ssh.rs
// hides the echo until the hook's first OSC 7 arrives. They end with CR, what
// the Enter key sends: fish takes LF as "insert a line".

/// bash: idempotent; prepends to the EXISTING PROMPT_COMMAND (never clobbers)
/// a function that emits OSC 7 with $PWD (% and space encoded) and preserves
/// `$?` for the user's own prompt code. Without ignorespace the line would
/// land in the history, so it deletes its own entry.
pub fn bash_snippet() -> String {
    concat!(
        r#" if [[ "${PROMPT_COMMAND[*]}" != *rusticterm_osc7* ]]; then "#,
        r#"rusticterm_osc7() { local r=$? p=${PWD//\%/%25}; "#,
        r#"printf '\e]7;file://localhost%s\a' "${p// /%20}"; return $r; }; "#,
        r#"PROMPT_COMMAND="rusticterm_osc7${PROMPT_COMMAND:+;$PROMPT_COMMAND}"; fi; "#,
        r#"[[ $HISTCONTROL == *ignore[sb]* ]] || history -d -1"#,
        "\r"
    )
    .to_string()
}

/// zsh: idempotent push into precmd_functions (runs before every prompt).
pub fn zsh_snippet() -> String {
    concat!(
        r#" if ! typeset -f rusticterm_osc7 >/dev/null; then "#,
        r#"rusticterm_osc7() { local r=$? p=${PWD//\%/%25}; "#,
        r#"printf '\e]7;file://localhost%s\a' "${p// /%20}"; return $r; }; "#,
        r#"precmd_functions+=(rusticterm_osc7); fi"#,
        "\r"
    )
    .to_string()
}

/// fish: idempotent function on the fish_prompt event.
pub fn fish_snippet() -> String {
    concat!(
        r#" if not functions -q rusticterm_osc7; "#,
        r#"function rusticterm_osc7 --on-event fish_prompt; "#,
        r#"set -l p (string replace -a -- '%' '%25' $PWD); "#,
        r#"set p (string replace -a -- ' ' '%20' $p); "#,
        r#"printf '\e]7;file://localhost%s\a' "$p"; end; end"#,
        "\r"
    )
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- Osc7Parser --------------------------------------------------------

    #[test]
    fn osc7_basic() {
        // ESC ] 7 ; file://localhost<abs path> BEL
        let seq = b"\x1b]7;file://localhost/home/fork/proj\x07";
        let mut p = Osc7Parser::new();
        // Everything but the terminator: nothing yet.
        assert_eq!(p.feed(&seq[..seq.len() - 1]), None);
        // The BEL completes the sequence.
        assert_eq!(
            p.feed(&seq[seq.len() - 1..]),
            Some("/home/fork/proj".to_string())
        );
    }

    #[test]
    fn osc7_split_across_chunks() {
        // Feed the sequence byte-by-byte: the state machine must survive
        // arbitrary chunk boundaries and emit exactly once.
        let seq = b"\x1b]7;file://localhost/home/fork\x07";
        let mut p = Osc7Parser::new();
        let mut hits = 0;
        let mut got = None;
        for &b in seq {
            if let Some(path) = p.feed(&[b]) {
                hits += 1;
                got = Some(path);
            }
        }
        assert_eq!(hits, 1, "exactly one emission per sequence");
        assert_eq!(got.as_deref(), Some("/home/fork"));
    }

    #[test]
    fn osc7_bel_and_st_terminators() {
        let mut p = Osc7Parser::new();
        assert_eq!(
            p.feed(b"\x1b]7;file://localhost/home/a\x07"),
            Some("/home/a".to_string()),
            "BEL terminator"
        );
        assert_eq!(
            p.feed(b"\x1b]7;file://localhost/home/b\x1b\\"),
            Some("/home/b".to_string()),
            "ST (ESC backslash) terminator"
        );
    }

    #[test]
    fn osc7_percent_decoded() {
        // Canonical wire shape (what the pinned snippets emit and every
        // shell integration does): path slashes stay LITERAL, only '%' and
        // spaces are encoded — %25 -> %, %20 -> space.
        let mut p = Osc7Parser::new();
        assert_eq!(
            p.feed(b"\x1b]7;file://localhost/home/my%20project/100%25\x07"),
            Some("/home/my project/100%".to_string())
        );
        // Invalid escapes pass through literally (lenient decode).
        assert_eq!(
            p.feed(b"\x1b]7;file://localhost/home/100%zz\x07"),
            Some("/home/100%zz".to_string())
        );
    }

    #[test]
    fn osc7_relative_rejected() {
        // No leading '/' after decode -> not absolute -> None.
        let mut p = Osc7Parser::new();
        assert_eq!(p.feed(b"\x1b]7;home%2Ffork\x07"), None);
        // Scheme + authority but no path at all -> None.
        assert_eq!(p.feed(b"\x1b]7;file://localhost\x07"), None);
        assert_eq!(p.feed(b"\x1b]7;file://\x07"), None);
        // An empty OSC 7 -> None.
        assert_eq!(p.feed(b"\x1b]7;\x07"), None);
    }

    #[test]
    fn osc7_other_osc_ignored() {
        // OSC 0 / OSC 2 (window titles) must not emit and must not desync.
        let mut p = Osc7Parser::new();
        assert_eq!(p.feed(b"\x1b]0;my title\x07"), None);
        assert_eq!(p.feed(b"\x1b]2;t7\x1b\\"), None);
        // A valid OSC 7 after them still works.
        assert_eq!(
            p.feed(b"\x1b]7;file://localhost/home/x\x07"),
            Some("/home/x".to_string())
        );
    }

    #[test]
    fn osc7_oversized_resyncs() {
        // A payload over the 4096 B cap: dropped, resync to ground, no panic.
        let mut p = Osc7Parser::new();
        let mut big = b"\x1b]7;file://localhost".to_vec();
        big.extend(std::iter::repeat(b'A').take(5000));
        big.push(b'\x07');
        assert_eq!(p.feed(&big), None);
        // The scanner resynced: a normal sequence right after still works.
        assert_eq!(
            p.feed(b"\x1b]7;file://localhost/home/y\x07"),
            Some("/home/y".to_string())
        );
    }

    // ---- Shell probe (exec channel) ----------------------------------------

    #[test]
    fn probe_answer_detects_shells() {
        let p = |b: &[u8]| parse_probe_answer(b);
        assert_eq!(
            p(b"RUSTICTERM_PROBE:5.2.15(1)-release||\n"),
            Some(ShellKind::Bash)
        );
        assert_eq!(p(b"RUSTICTERM_PROBE:|5.9|\n"), Some(ShellKind::Zsh));
        assert_eq!(p(b"RUSTICTERM_PROBE:||3.7.1\r\n"), Some(ShellKind::Fish));
        // rc-file noise around the answer
        assert_eq!(
            p(b"hello\nxRUSTICTERM_PROBE:5.2||\nbye"),
            Some(ShellKind::Bash)
        );
    }

    #[test]
    fn probe_answer_rejects_everything_else() {
        assert_eq!(parse_probe_answer(b""), None);
        assert_eq!(
            parse_probe_answer(b"RUSTICTERM_PROBE:||\n"),
            None,
            "plain sh"
        );
        // RouterOS / an echoing server: the literal placeholders are no version.
        assert_eq!(
            parse_probe_answer(b"bad command name printf (line 1 column 1)\n"),
            None
        );
        assert_eq!(parse_probe_answer(probe_line().as_bytes()), None);
    }

    // ---- Snippets ----------------------------------------------------------

    #[test]
    fn snippets_are_one_line_with_leading_space() {
        for (name, s, hook) in [
            ("bash", bash_snippet(), "PROMPT_COMMAND"),
            ("zsh", zsh_snippet(), "precmd_functions+="),
            ("fish", fish_snippet(), "fish_prompt"),
        ] {
            assert!(
                s.starts_with(' '),
                "{name}: leading space keeps it out of history"
            );
            assert_eq!(
                s.matches(['\r', '\n']).count(),
                1,
                "{name}: exactly one line"
            );
            assert!(s.ends_with('\r'), "{name}: Enter");
            assert!(s.contains("]7;file://localhost"), "{name}: emits OSC 7");
            assert!(s.contains(hook), "{name}: hook token");
        }
        assert!(bash_snippet().contains("${PROMPT_COMMAND:+;$PROMPT_COMMAND}"));
    }
}
