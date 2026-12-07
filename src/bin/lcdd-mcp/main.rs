//! lcdd-mcp: MCP server on stdio that forwards tool calls to a running lcdd daemon.
//! One JSON-RPC message per line on stdin, responses on stdout, logs on stderr.

use std::io::{self, BufRead, Read, Write};
use std::net::SocketAddr;
use std::process::ExitCode;

mod base64;
mod client;
mod mcp;

use client::HttpLcd;

const USAGE: &str = "\
usage: lcdd-mcp [--daemon ADDR:PORT]

MCP server on stdio; forwards tool calls to the lcdd REST API.

options:
  --daemon ADDR:PORT     lcdd REST API address            (default 127.0.0.1:8523)
  --help                 show this help
  --version              show the version";

/// Longest accepted input line: a full-screen PNG in base64 fits well below this.
const MAX_LINE: u64 = 8 * 1024 * 1024;

/// What the command line asks for.
enum Command {
    Run(SocketAddr),
    Help,
    Version,
}

/// Parses the arguments after the program name. The error is a message for the user.
fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<Command, String> {
    let mut addr: Option<SocketAddr> = None;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--daemon" => {
                let v = it.next().ok_or("--daemon: missing value")?;
                let parsed = v.parse().map_err(|_| format!("--daemon: invalid address '{v}'"))?;
                if addr.replace(parsed).is_some() {
                    return Err("--daemon: given more than once".into());
                }
            }
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            _ => return Err(format!("unknown argument '{a}'")),
        }
    }
    Ok(Command::Run(addr.unwrap_or(SocketAddr::from(([127, 0, 0, 1], 8523)))))
}

fn main() -> ExitCode {
    let addr = match parse_args(std::env::args().skip(1)) {
        Ok(Command::Run(a)) => a,
        Ok(Command::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(Command::Version) => {
            println!("lcdd-mcp {}", lcdd::version());
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("lcdd-mcp: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    eprintln!("lcdd-mcp: forwarding to http://{addr}");
    match run(&HttpLcd::new(addr)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lcdd-mcp: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Answers the messages on stdin until EOF.
fn run(lcd: &HttpLcd) -> io::Result<()> {
    let stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    let mut reader = stdin.take(MAX_LINE);
    let mut line = Vec::new();
    loop {
        line.clear();
        reader.set_limit(MAX_LINE);
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            // EOF: the client closed stdin
            return Ok(());
        }
        if line.last() != Some(&b'\n') && n as u64 == MAX_LINE {
            return Err(io::Error::other("input line too long"));
        }
        let msg = line.trim_ascii();
        if msg.is_empty() {
            continue;
        }
        if let Some(resp) = mcp::handle_bytes(lcd, msg) {
            // serde_json never emits raw newlines, so one response is one line
            serde_json::to_writer(&mut stdout, &resp)?;
            stdout.write_all(b"\n")?;
            stdout.flush()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // the man page and the bash completion follow USAGE and the crate version
    #[test]
    fn man_page_and_completion() {
        let man = include_str!("../../../contrib/man/lcdd-mcp.1");
        let completion = include_str!("../../../contrib/bash-completion/lcdd-mcp");
        let th = man.lines().find(|l| l.starts_with(".TH ")).expect(".TH line");
        assert!(th.contains(&format!("\"lcdd {}\"", env!("CARGO_PKG_VERSION"))), "{th}");
        let mut opts: Vec<&str> = USAGE
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .filter(|w| w.starts_with("--") && w.len() > 2)
            .collect();
        opts.sort_unstable();
        opts.dedup();
        assert!(opts.contains(&"--daemon"));
        for opt in opts {
            assert!(man.contains(&opt.replace('-', "\\-")), "{opt} not in lcdd-mcp.1");
            assert!(completion.contains(opt), "{opt} not in the bash completion");
        }
    }

    #[test]
    fn args() {
        assert!(matches!(parse_args(Vec::new()), Ok(Command::Run(a)) if a.port() == 8523));
        assert!(matches!(parse_args(["--daemon".into(), "[::1]:1".into()]), Ok(Command::Run(a)) if a.port() == 1));
        assert!(matches!(parse_args(["--help".into()]), Ok(Command::Help)));
        assert!(matches!(parse_args(["-V".into()]), Ok(Command::Version)));
        assert!(parse_args(["--daemon".into()]).is_err());
        assert!(parse_args(["--daemon".into(), "[::1]:1".into(), "--daemon".into(), "[::1]:2".into()]).is_err());
        assert!(parse_args(["x".into()]).is_err());
    }
}
