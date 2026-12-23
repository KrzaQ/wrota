//! Asks one server for its tmux sessions.

use std::fmt;
use std::io::ErrorKind;
use std::process::{Output, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::process::Command;

use crate::config::Server;
use crate::shell_quote;

/// The name comes last, because it is the only field that can contain `|`.
const FORMAT: &str =
    "#{session_attached}|#{session_last_attached}|#{session_created}|#{session_name}";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub name: String,
    /// The number of attached clients.
    pub clients: u32,
    /// When a client last attached, or the creation time if none ever did.
    pub last_used: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeError {
    Timeout(Duration),
    Unreachable(String),
    LoginRefused(String),
    NoTmux,
    Other(String),
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Timeout(t) => write!(f, "no answer in {} s", t.as_secs()),
            Self::Unreachable(why) => write!(f, "cannot connect: {why}"),
            Self::LoginRefused(why) => write!(f, "login refused: {why}"),
            Self::NoTmux => write!(f, "tmux not found on this server"),
            Self::Other(why) => write!(f, "{why}"),
        }
    }
}

pub type ProbeResult = Result<Vec<Session>, ProbeError>;

pub async fn probe(server: Server, timeout: Duration) -> ProbeResult {
    // ConnectTimeout does not cover a server that accepts the connection and
    // then goes silent, so the whole probe has its own limit.
    match tokio::time::timeout(timeout, command(&server, timeout).output()).await {
        Err(_) => Err(ProbeError::Timeout(timeout)),
        Ok(Err(e)) if server.local && e.kind() == ErrorKind::NotFound => Err(ProbeError::NoTmux),
        Ok(Err(e)) => Err(ProbeError::Other(format!("cannot start: {e}"))),
        Ok(Ok(output)) => interpret(&output, server.local),
    }
}

fn command(server: &Server, timeout: Duration) -> Command {
    // -u keeps tmux from replacing non-ASCII letters when the server has no
    // UTF-8 locale in a non-interactive ssh session.
    let mut cmd;
    if server.local {
        cmd = Command::new(&server.tmux);
        cmd.args(["-u", "list-sessions", "-F", FORMAT]);
    } else {
        cmd = Command::new("ssh");
        cmd.args(["-T", "-o", "BatchMode=yes"])
            .args(["-o", &format!("ConnectTimeout={}", timeout.as_secs())])
            // A probe must not open the forwards that the alias defines, nor
            // leave a master connection that keeps our stderr pipe open.
            .args(["-o", "ClearAllForwardings=yes", "-o", "ControlMaster=no"])
            .args(["-o", "RemoteCommand=none", "--", &server.ssh])
            .arg(format!(
                "{} -u list-sessions -F {}",
                shell_quote(&server.tmux),
                shell_quote(FORMAT)
            ));
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

fn interpret(output: &Output, local: bool) -> ProbeResult {
    if output.status.success() {
        return Ok(parse(&String::from_utf8_lossy(&output.stdout)));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let why = last_line(&stderr);
    match output.status.code() {
        Some(255) if !local => {
            let refused = [
                "Permission denied",
                "Too many authentication failures",
                "Host key verification failed",
            ];
            if refused.iter().any(|r| stderr.contains(r)) {
                Err(ProbeError::LoginRefused(why))
            } else {
                Err(ProbeError::Unreachable(why))
            }
        }
        Some(126 | 127) => Err(ProbeError::NoTmux),
        _ if no_tmux_server(&stderr) => Ok(Vec::new()),
        _ => Err(ProbeError::Other(why)),
    }
}

/// tmux exits with an error when nothing runs. For us that is an empty list.
fn no_tmux_server(stderr: &str) -> bool {
    stderr.contains("no server running on")
        || stderr.contains("no sessions")
        || (stderr.contains("error connecting to") && stderr.contains("No such file or directory"))
}

/// The last line of an error is the cause. ssh prints its `**` warnings first.
fn last_line(stderr: &str) -> String {
    stderr
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty() && !l.starts_with("**"))
        .unwrap_or("unknown error")
        .to_string()
}

/// Skips lines in another format, such as text printed by a shell startup file.
fn parse(stdout: &str) -> Vec<Session> {
    let mut sessions: Vec<Session> = stdout.lines().filter_map(parse_line).collect();
    sessions.sort_by(|a, b| {
        b.last_used
            .cmp(&a.last_used)
            .then_with(|| a.name.cmp(&b.name))
    });
    sessions
}

fn parse_line(line: &str) -> Option<Session> {
    let mut fields = line.splitn(4, '|');
    let clients = fields.next()?.parse().ok()?;
    let attached = fields.next()?;
    let created = fields.next()?.parse().ok()?;
    let name = fields.next().filter(|n| !n.is_empty())?.to_string();
    let last_used = if attached.is_empty() {
        created
    } else {
        attached.parse().ok()?
    };
    Some(Session {
        name,
        clients,
        last_used,
    })
}

/// How long ago `then` was, in the largest whole unit.
pub fn age(then: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    // The clock of the server can be ahead of ours.
    match now.saturating_sub(then) {
        s @ 0..60 => format!("{s}s"),
        s @ 60..3600 => format!("{}m", s / 60),
        s @ 3600..86400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    fn run(code: i32, stdout: &str, stderr: &str) -> ProbeResult {
        let output = Output {
            status: ExitStatus::from_raw(code << 8),
            stdout: stdout.into(),
            stderr: stderr.into(),
        };
        interpret(&output, false)
    }

    #[test]
    fn newest_attach_first_and_creation_as_fallback() {
        let out = "0|100|10|old\nWelcome!\n2|300|20|new\n0||200|never|attached\n";
        let sessions = run(0, out, "").unwrap();
        let names: Vec<_> = sessions.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["new", "never|attached", "old"]);
        assert_eq!(sessions[0].clients, 2);
        assert_eq!(sessions[1].last_used, 200);
    }

    #[test]
    fn no_server_means_no_sessions() {
        for stderr in [
            "no server running on /tmp/tmux-1000/default",
            "error connecting to /tmp/tmux-1000/default (No such file or directory)",
        ] {
            assert_eq!(run(1, "", stderr), Ok(vec![]));
        }
        assert!(run(1, "", "error connecting to /tmp/x (Permission denied)").is_err());
    }

    #[test]
    fn tells_failures_apart() {
        assert_eq!(
            run(127, "", "zsh:1: command not found: tmux"),
            Err(ProbeError::NoTmux)
        );
        assert_eq!(
            run(
                255,
                "",
                "** WARNING: old key exchange\r\nkq@h: Permission denied (publickey).\r\n"
            ),
            Err(ProbeError::LoginRefused(
                "kq@h: Permission denied (publickey).".into()
            ))
        );
        assert_eq!(
            run(
                255,
                "",
                "ssh: connect to host h port 22: No route to host\n** upgrade"
            ),
            Err(ProbeError::Unreachable(
                "ssh: connect to host h port 22: No route to host".into()
            ))
        );
    }
}
