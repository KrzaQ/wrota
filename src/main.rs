//! `wr` shows the tmux sessions of several servers and attaches to one.

mod attach;
mod config;
mod probe;
mod tui;

use std::io::{ErrorKind, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Parser;
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

use config::{Config, Server};
use probe::ProbeResult;

const INSIDE_TMUX: &str = "already inside tmux: detach first, then run wr again";

#[derive(Parser)]
#[command(
    name = "wr",
    version,
    about = "Pick a tmux session on one of your servers and attach to it",
    override_usage = "wr [OPTIONS]                     Show all sessions and pick one\n       \
                      wr [OPTIONS] ls                  Print all sessions as text\n       \
                      wr [OPTIONS] [SERVER] SESSION    Attach to a session"
)]
struct Cli {
    /// `ls`, or a session name, optionally after a server name
    #[arg(num_args = 0..=2, value_name = "ARGS")]
    args: Vec<String>,
    /// Detach the other clients of the session
    #[arg(short = 'd', long)]
    detach_others: bool,
    /// Use this config file
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("wr: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<u8> {
    let path = match cli.config {
        Some(path) => path,
        None => {
            let path = config::default_path()?;
            if !path.exists() {
                eprintln!("wr: no config. Create {}, for example:\n", path.display());
                eprint!("{}", config::EXAMPLE);
                return Ok(1);
            }
            path
        }
    };
    let config = Config::load(&path)?;
    let inside_tmux = std::env::var_os("TMUX").is_some_and(|v| !v.is_empty());

    let args: Vec<&str> = cli.args.iter().map(String::as_str).collect();
    match args[..] {
        [] if is_terminal() => pick(&config, inside_tmux, String::new(), None),
        [] | ["ls"] => list(&config),
        _ if inside_tmux => bail!(INSIDE_TMUX),
        [session] => find(&config, session, cli.detach_others),
        [server, session] => {
            let server = config
                .servers
                .iter()
                .find(|s| s.ssh == server)
                .with_context(|| format!("server {server:?} is not in {}", path.display()))?;
            attach::attach(server, session, cli.detach_others)
        }
        _ => unreachable!("clap accepts at most two arguments"),
    }
}

fn is_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// Runs the TUI, then attaches to the session that the user picked.
fn pick(
    config: &Config,
    inside_tmux: bool,
    filter: String,
    known: Option<Vec<ProbeResult>>,
) -> Result<u8> {
    match tui::run(config, inside_tmux, filter, known)? {
        Some(choice) => attach::attach(
            &config.servers[choice.server],
            &choice.session,
            choice.detach_others,
        ),
        None => Ok(0),
    }
}

fn list(config: &Config) -> Result<u8> {
    let runtime = Runtime::new()?;
    let width = config
        .servers
        .iter()
        .map(|s| s.ssh.len())
        .max()
        .unwrap_or(0);
    let mut code = 0;
    for (server, task) in start_probes(&runtime, config) {
        match runtime.block_on(task)? {
            Ok(sessions) => {
                for s in sessions {
                    let line = format!(
                        "{:width$}  {:>4}  {}  {}",
                        server.ssh,
                        probe::age(s.last_used),
                        if s.clients > 0 { '*' } else { ' ' },
                        printable(&s.name),
                    );
                    match writeln!(std::io::stdout(), "{line}") {
                        // The reader has seen enough, as in `wr ls | head -3`.
                        Err(e) if e.kind() == ErrorKind::BrokenPipe => return Ok(code),
                        other => other?,
                    }
                }
            }
            Err(e) => {
                eprintln!("wr: {}: {}", server.ssh, printable(&e.to_string()));
                code = 1;
            }
        }
    }
    Ok(code)
}

/// Attaches when exactly one server has this session. When the name is not
/// enough, lets the user pick from the sessions that contain it.
fn find(config: &Config, wanted: &str, detach_others: bool) -> Result<u8> {
    let results = {
        let runtime = Runtime::new()?;
        start_probes(&runtime, config)
            .into_iter()
            .map(|(_, task)| Ok(runtime.block_on(task)?))
            .collect::<Result<Vec<ProbeResult>>>()?
    };
    let sessions = || {
        config
            .servers
            .iter()
            .zip(&results)
            .flat_map(|(server, r)| r.iter().flatten().map(move |s| (server, s.name.as_str())))
    };
    let exact: Vec<&Server> = sessions()
        .filter(|(_, name)| *name == wanted)
        .map(|(server, _)| server)
        .collect();
    let similar: Vec<String> = sessions()
        .filter(|(_, name)| tui::matches(name, wanted))
        .map(|(server, name)| format!("{} {}", server.ssh, printable(name)))
        .collect();

    // The TUI shows the failed servers itself.
    let choose = exact.len() != 1 && !similar.is_empty();
    if choose && is_terminal() {
        return pick(config, false, wanted.to_string(), Some(results));
    }
    for (server, result) in config.servers.iter().zip(&results) {
        if let Err(e) = result {
            eprintln!("wr: {}: {}", server.ssh, printable(&e.to_string()));
        }
    }
    match exact[..] {
        [server] => attach::attach(server, wanted, detach_others),
        _ if choose => bail!("{wanted:?} is not one session:\n  {}", similar.join("\n  ")),
        _ => bail!("no session {wanted:?}"),
    }
}

/// Starts all probes at once, so that a slow server does not delay the others.
fn start_probes<'a>(
    runtime: &Runtime,
    config: &'a Config,
) -> Vec<(&'a Server, JoinHandle<ProbeResult>)> {
    config
        .servers
        .iter()
        .map(|s| (s, runtime.spawn(probe::probe(s.clone(), config.timeout()))))
        .collect()
}

/// Quotes one word for a POSIX shell.
fn shell_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// Text from a server must not send control sequences to this terminal.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}
