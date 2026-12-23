//! Hands the terminal over to a tmux session.

use std::io::Write;
use std::os::unix::process::ExitStatusExt;
use std::process::Command;

use anyhow::{Context, Result};

use crate::config::Server;
use crate::shell_quote;

/// Turns off the mouse and focus reporting that tmux switches on.
const RESET_MODES: &str = "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1004l\x1b[?1006l";

/// Attaches, waits until the user leaves, and returns the exit code.
///
/// This does not use `exec`. When the connection drops, tmux has no chance to
/// reset the terminal, so somebody has to stay behind and do it.
pub fn attach(server: &Server, session: &str, detach_others: bool) -> Result<u8> {
    let mut cmd = command(server, session, detach_others);
    let status = cmd
        .status()
        .with_context(|| format!("cannot start {}", cmd.get_program().display()))?;
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    if !server.local && code == 255 {
        let mut out = std::io::stdout();
        out.write_all(RESET_MODES.as_bytes())?;
        out.flush()?;
    }
    Ok(u8::try_from(code).unwrap_or(1))
}

fn command(server: &Server, session: &str, detach_others: bool) -> Command {
    // `=` makes tmux match the exact name, not a prefix.
    let target = format!("={session}");
    let mut args = vec!["-u", "attach-session"];
    if detach_others {
        args.push("-d");
    }
    args.extend(["-t", &target]);

    if server.local {
        let mut cmd = Command::new(&server.tmux);
        cmd.args(args);
        return cmd;
    }
    // The shell on the server parses this again. The quotes also stop zsh from
    // expanding a word that starts with `=` to the path of a command.
    let remote: Vec<String> = std::iter::once(server.tmux.as_str())
        .chain(args)
        .map(shell_quote)
        .collect();
    let mut cmd = Command::new("ssh");
    cmd.args(["-t", "-o", "RemoteCommand=none", "--", &server.ssh])
        .arg(remote.join(" "));
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn args(local: bool, session: &str, detach: bool) -> Vec<String> {
        let mut config: Config = toml::from_str("[[server]]\nssh = 'kq'").unwrap();
        config.servers[0].local = local;
        let cmd = command(&config.servers[0], session, detach);
        std::iter::once(cmd.get_program())
            .chain(cmd.get_args())
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn remote_command_is_quoted() {
        assert_eq!(
            args(false, "it's; rm", false).last().unwrap(),
            r"'tmux' '-u' 'attach-session' '-t' '=it'\''s; rm'"
        );
    }

    #[test]
    fn local_command_has_no_shell() {
        assert_eq!(
            args(true, "a b", true),
            ["tmux", "-u", "attach-session", "-d", "-t", "=a b"]
        );
    }
}
