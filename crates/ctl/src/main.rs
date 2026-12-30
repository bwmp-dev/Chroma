use anyhow::{Context, Result, bail, ensure};
use protocol::{Mode, Request, Response, Screenshot};
use std::io::{self, IsTerminal};

const HELP: &str = "chroma-ctl capabilities | status | clip | record start|stop | screenshot [region|active|controls|last-region|full-screen] [--save] [--delay SECONDS] | frame | request
Connects to the running chroma-service. Commands print one JSON reply.
request reads one UTF-8 JSON line from stdin, for example \"GetConfig\" or {\"Screenshot\":{\"mode\":\"region\"}}.
frame writes a JSON Frame header, a newline, then width × height × 4 bytes of top-down BGRX8.";

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let request = match args.first().map(String::as_str) {
        None | Some("-h" | "--help") => {
            println!("{HELP}");
            return Ok(());
        }
        Some("capabilities") if args.len() == 1 => Request::Capabilities,
        Some("status") if args.len() == 1 => Request::Status,
        Some("clip") if args.len() == 1 => Request::SaveClip,
        Some("record") => match args[1..].iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["start"] => Request::StartRecording,
            ["stop"] => Request::StopRecording,
            _ => bail!("{HELP}"),
        },
        Some("frame") if args.len() == 1 => Request::DesktopFrame,
        Some("request") if args.len() == 1 => protocol::read_message(&mut io::stdin().lock())?
            .context("expected a JSON request on stdin")?,
        Some("screenshot") => {
            let mut options = args[1..].iter().map(String::as_str).peekable();
            let mode = options.next_if(|arg| !arg.starts_with("--"));
            let mode = Mode::from_name(mode.unwrap_or("region")).context(HELP)?;
            let mut shot = Screenshot::from(mode);
            while let Some(option) = options.next() {
                match option {
                    "--save" => shot.save = true,
                    "--delay" => {
                        let seconds = options.next().context(HELP)?;
                        shot.delay_seconds = seconds.parse().context(HELP)?;
                    }
                    _ => bail!("{HELP}"),
                }
            }
            Request::Screenshot(shot)
        }
        _ => bail!("{HELP}"),
    };
    ensure!(
        !matches!(request, Request::DesktopFrame) || !io::stdout().is_terminal(),
        "Redirect the binary frame output to a file or pipe"
    );
    let response = protocol::send(&request).context("Could not reach chroma-service")?;
    protocol::write_response(&mut io::stdout().lock(), &response)?;
    if matches!(response, Response::Error(_)) {
        std::process::exit(1);
    }
    Ok(())
}
