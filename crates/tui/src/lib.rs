//! daffy-tui: the fleet dashboard in a terminal.
//!
//! The interactive workspace consumes fleetd's components as data: routes,
//! collections, records and actions. It owns its panes, navigation, selection
//! and inspector. Only `--print` lays out an entire document. Both paths
//! share the component vocabulary and need no page-specific endpoints.
//!
//! - `html`, `style`, `chart`, `layout`: markup to lines of styled text;
//! - `vocab`: the tags and classes the layout knows;
//! - `page`: a page's links, forms, stream and patches;
//! - `app`: workspace state and screen composition, with no IO;
//! - `keys`, `screen`, `term`: the terminal;
//! - `net`: the dashboard over HTTP.

mod app;
mod chart;
mod html;
mod keys;
mod layout;
mod net;
mod page;
mod screen;
mod style;
mod term;
#[cfg(test)]
mod tests;
mod vocab;

use std::ffi::OsString;
use std::io::{self, Write};
use std::sync::Arc;

use clap::Parser;

use crate::net::{Client, Config, Error};
use crate::page::{Page, Request};

/// A page of the dashboard as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    /// The lines, none wider than the width asked for.
    pub lines: Vec<String>,
    /// The tags (`<x>`) and classes (`.x`) the terminal does not know.
    pub unknown: Vec<String>,
}

/// Lays the page `markup` out in `width` columns; with `open`, every
/// folded part is open.
#[must_use]
pub fn render(markup: &str, width: usize, open: bool, hints: bool) -> Rendered {
    let dom = html::parse(markup);
    let view = layout::View { open_all: open, hints, ..layout::View::default() };
    let lines = layout::layout(&dom, width, &view).lines;
    let lines = lines.iter().map(|l| style::plain(l).trim_end().to_owned()).collect();
    Rendered { lines, unknown: vocab::unknown(&dom) }
}

/// First interactive frame for fixture audits. Uses the same load and
/// selection path as the terminal, without starting a network stream.
#[must_use]
pub fn preview(markup: &str, rows: usize, cols: usize) -> Vec<String> {
    let mut app = app::App::new(rows, cols);
    app.open("/");
    let page = app::Fetched { url: "/".into(), status: 200, body: markup.into() };
    app.handle(app::Event::Loaded { id: 1, result: Ok(page) });
    app.frame().iter().map(|line| style::plain(line)).collect()
}

/// A keyboard-first fleet workspace with live records, forms and charts.
#[derive(Debug, Parser)]
#[command(
    name = "daffy-tui",
    version,
    about,
    after_help = "Keys: j/k rows, J/K buffers, M inspect, Space e explorer, f hints, ? help. Exit codes: 0 ok, 1 error, 2 usage, \
    3 no such page, 9 no answer from the dashboard."
)]
struct Cli {
    /// The page to open: a path of the dashboard, as /agents/pm/log
    #[arg(default_value = "/")]
    path: String,
    /// The dashboard's address, as `https://fleet.example:8000`
    #[arg(long, env = "DAFFY_DASHBOARD_URL")]
    url: String,
    /// A header for every request, as 'Name: value' (repeatable)
    #[arg(long = "header", value_name = "HEADER")]
    headers: Vec<String>,
    /// A shell command that prints a VM token; sent as X-Exedev-Authorization
    #[arg(long, env = "DAFFY_TUI_TOKEN_CMD", value_name = "COMMAND")]
    token_cmd: Option<String>,
    /// Print the page as text and exit
    #[arg(long)]
    print: bool,
    /// With --print: the columns (default: the terminal's, or 100)
    #[arg(long, value_name = "COLUMNS", requires = "print")]
    width: Option<usize>,
    /// With --print: open every folded part
    #[arg(long, requires = "print")]
    open: bool,
}

/// The process's ends, so that tests can stand in for them.
pub struct Io<'a> {
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
    /// Stdout is a terminal that takes colors.
    pub color: bool,
    /// Stdin and stdout are a terminal: the browser can run.
    pub terminal: bool,
}

/// Prints one page; the exit code follows the page's status.
fn print(cli: &Cli, client: &Client, io: &mut Io<'_>) -> Result<u8, Error> {
    let path = if cli.path.starts_with('/') { cli.path.clone() } else { format!("/{}", cli.path) };
    let got = client.request(&Request::Get(path))?;
    let page = Page::new(&got.url, got.status, &got.body);
    let columns = term::Tty::columns().filter(|_| io.color);
    let width = cli.width.or(columns).unwrap_or(layout::WIDE);
    let view = layout::View { open_all: cli.open, ..layout::View::default() };
    let lines = layout::layout(&page.dom, width, &view).lines;
    let wrote = writeln!(io.out, "{}", screen::text(&lines, io.color));
    wrote.map_err(|e| Error::Terminal(format!("stdout: {e}")))?;
    match got.status {
        0..400 => Ok(0),
        status => Err(Error::Status { url: got.url, status }),
    }
}

fn browse(cli: &Cli, client: Client, terminal: bool) -> Result<u8, Error> {
    if !terminal {
        return Err(Error::Terminal("daffy-tui needs a terminal on stdin and stdout".into()));
    }
    let mut tty = term::Tty::open()?;
    let input = tty.input();
    let ran = term::run(&Arc::new(client), &cli.path, input, &mut io::stdout(), &mut tty);
    drop(tty);
    ran.map(|()| 0).map_err(|e| Error::Terminal(format!("stdout: {e}")))
}

/// Runs `daffy-tui` with `args`; the exit code.
pub fn run(args: impl IntoIterator<Item = OsString>, mut io: Io<'_>) -> u8 {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => {
            let help = !e.use_stderr();
            let _ = write!(if help { &mut *io.out } else { &mut *io.err }, "{e}");
            return if help { 0 } else { 2 };
        }
    };
    let config = Config {
        url: cli.url.clone(),
        headers: cli.headers.clone(),
        token_cmd: cli.token_cmd.clone(),
    };
    let done = Client::new(&config).and_then(|client| {
        if cli.print { print(&cli, &client, &mut io) } else { browse(&cli, client, io.terminal) }
    });
    match done {
        Ok(code) => code,
        Err(e) => {
            let _ = writeln!(io.err, "✗ {}: {e}\n  {}", e.code(), e.hint());
            e.exit()
        }
    }
}
