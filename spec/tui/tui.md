# tui

Status: **built** (seeds daffy-859cbc, daffy-4352dd, daffy-0a2c92). `crates/tui`, binary `daffy-tui`.

## Purpose

`daffy-tui` shows the fleet dashboard (`fleetd/dashboard.md`) in a
terminal: every page, its links, its forms and its live updates. It is a
second way to read the dashboard, for an operator in a shell. The web
dashboard stays the primary one (`human/human-spec.md`, "Non-Goals").

The terminal owns the interaction model. fleetd's `ui` components are
its data source over HTTP, not a prescription for the screen layout.
A menu or tab strip supplies destinations. Each primary table and log
becomes an independent record buffer, with a fixed header and an inspector
showing fields that do not fit in the list. Overview holds charts, folds,
forms and other content; the header's controls live in Account. Local
buffers share form state and keep separate positions. The selected record
is anchored by element key across live updates. `--print` remains a whole
document, without terminal chrome. Neither path hard-codes routes.

## Data

### Command

```
daffy-tui [PATH] --url <address> [--header 'Name: value']... [--token-cmd <command>]
daffy-tui [PATH] --url <address> --print [--width <columns>] [--open]
```

| argument | meaning |
|---|---|
| `PATH` | the page to open, a path of the dashboard. Default `/` |
| `--url` | the dashboard's address, as `https://fleet.example:8000`. Required. Also `DAFFY_DASHBOARD_URL` |
| `--header` | a header for every request. Repeatable |
| `--token-cmd` | a shell command that prints an exe.dev VM token. Also `DAFFY_TUI_TOKEN_CMD`. The token goes in `X-Exedev-Authorization: Bearer <token>`. The command runs again when its token is 240 s old (a VM token lives 300 s) |
| `--print` | write the page as text on stdout and exit. No terminal needed |
| `--width` | with `--print`: the columns. Default: the terminal's, or 100 |
| `--open` | with `--print`: every folded part (`details`) is open |

`--print` writes colors only when stdout is a terminal and `NO_COLOR` is
not set.

### Document layout (`--print`) and shared components

The layout reads the tags and classes of "Class vocabulary"
(`fleetd/dashboard-design.md`). From 100 columns the page is laid out as
on a desktop (`.wide` shown, `.narrow` hidden); below 100 as on a phone.

| component | in the terminal |
|---|---|
| page frame (`hd`, `menu`, `meta`, `crumb`, `tabs`) | lines of links; a `count` in parentheses |
| `tiles`, `cells`, chart `row` | side by side as far as the width allows, else stacked |
| `cols` | two panes side by side from 120 columns |
| `kv` | each value beside its label |
| table | columns as wide as their longest value. Too wide: prose and code wrap first, then the other columns down to their longest word. A `stack` table shows each row as a block on a phone, and wherever its columns do not fit with their words whole |
| `heat` | one row a label, a cell a shade (`· ░ ▒ ▓ █`). Too narrow for every day: the newest days |
| `vbars`, `spark` | columns in eighths of a row, with the y and x labels |
| `line`, `scat` | braille dots, with the y and x labels |
| `hbars`, `meters`, `meter`, `seg` | one row a bar, the track as `░`; a meter's value (in the page only a tooltip) after it |
| `tl` | one row a lane; a point (an alert) as `●` |
| `legend`, `ramp` | a swatch and its name |
| `log`, `ln` | time, seq and kind in columns, the detail beside them |
| `box`, `fieldset`, `raw` | a rule down the left edge |
| `details` | `▸ summary`, and `▾ summary` with its content when open |
| link, button, input, checkbox, `textarea` | a focus target (below) |
| tone classes (`red`, `grn`, `amb`, `blu`, `gray`, `k1` to `k8`, `h0` to `h5`) | a color. A `bad` or `warn` row has a red or yellow mark at its left edge |

### Interactive layout

Overview measures terminal rows after wrapping, not CSS breakpoints.
Cards share equal-width lanes and each new card starts in the shortest
lane. Six stat tiles that would otherwise wrap four then two use two
threes. Adjacent chart rows become one deck: tall timelines and heatmaps
can sit beside one another, regardless of their web spans. Miniatures
share a line with their title when it fits. Short facts can pair up;
long values can use the full lane under their label. The split between
summary and controls is chosen from measured alternatives, including
stacking. Only the chosen layout registers key hints. These rules apply
to interactive buffers, not the printed document.

### Chart buffers

`C` opens the current page's Charts buffer at the terminal's full width,
including miniature figures promoted to full plots and their table folds
where present. `C` again restores the prior buffer and position. Plot
resolution is independent of tick count: eight rows for Cartesian charts,
four in a miniature. The expanded Charts buffer uses twelve or sixteen
rows when the whole deck still fits. A shelf in spare rows under a list or inspector
shows complete plots without taking rows away from records. Shelf charts
have no separate hints or interaction; open Charts for the tables.

Additional plots are derived from supplied data only. A numeric Inbox or
Waiting column paired with unique Agent names gives the ranked backlog.
A structured log gives counts by event kind for the loaded rows, not a
rate. Each shows up to eight bars with the total across the full loaded
set. Explicit percentages get an inline meter where it fits; the text
remains the source of the exact value.

### Reading the workspace

The list budgets space across the whole schema rather than cutting off
its right edge. Links, nonempty red fields, actions, activity plots and
status get priority over repeated values. Surviving columns keep source
order. A short plot is two samples per braille cell; the inspector keeps
the full-width chart. A bulk checkbox is `·` when clear, `×` when set.

The strip in the title maps **all records**, not just the viewport. Each
cell represents a contiguous range; a red mark takes precedence over a
warning. Marks come from `bad`/`warn` rows and nonempty `red`/`redb`
fields. They count records, not alerts. The solid cell marks the cursor.
While a search is active, the map shows matches instead. No server call
is needed to move between them.

`=` takes a local snapshot of the selected record's values. As the cursor
moves, the inspector shows changed fields and their prior values, including
when the same record receives a live patch. The comparison is by source
field, not visual row, hint code or rendered width. Pinning is local to
one buffer. `=` again clears it. In a narrow terminal the comparison takes
the list's place; `j`/`k` still move between records, `M` scrolls a long
inspector.

### Keys

| key | does |
|---|---|
| `C` | toggle the full-width chart deck and return to the previous buffer |
| `Space` | show leader keys |
| `F` | feedback to the current or selected agent. Enter sends a nonblank message after the recipient appears; Esc cancels |
| `V` / `Space v` | Neovim: open the current source / force a read-only view (below) |
| `Space e` | explorer: `j`/`k` select, `l` or Enter opens, Esc returns. Pinned at 115 columns; takes the pane on narrower terminals |
| `Space f`, `Space b` or `Space o` | filter destinations (local buffers, routes and active links), or recent paths. Tab/Shift-Tab, arrows or Ctrl-j/k move; Enter opens |
| `J` `K` or `}` `{` | next/previous local buffer |
| `j` `k`, Down Up | move by record, or by line in Overview; counts work, e.g. `5j`. The gutter shows relative numbers, absolute at the cursor |
| `h` `l`, `B` `E` | previous/next, first/last action on the row |
| `M`, Esc | maximize inspector, return. `j`/`k` scroll inside the maximized record. At 90 content columns the inspector also sits beside the list |
| Ctrl-d/u, Ctrl-f/b or PgDn/PgUp | half page, full page |
| `g` `G`, Home End | top, bottom; `42G` selects row 42 |
| `f` or type the letters of a key hint directly | highlight hints, or use a link or control (below) |
| Tab, Shift-Tab | the next, the previous link or control |
| Enter | on a link: open it. On `details`: open or close it. On a checkbox: set or clear it. On an input: edit its value on the bottom line (Enter keeps it, Esc drops it). On a `textarea`: edit its text in `$VISUAL`, else `$EDITOR`, else `vi`. On a button: send its form |
| `H` Backspace `[` Left Ctrl-o, `L` `]` Right | back, forward |
| `r` | reload |
| `:` | go to a path |
| `=` | pin/unpin the selected record for comparison |
| `/` or `Space s` | preview smart-case search while typing, including inspector fields. Enter keeps the result, Esc cancels. Esc in normal mode clears the search |
| `n`, `N` | next/previous search hit or, without a query, next/previous marked record. Wraps |
| `o` | open, or close, every folded part |
| `?`, `Space k` or `Space h` | help; `j`/`k` scroll |
| `q`, Ctrl-C | quit |

### Quick feedback

`F` uses the dashboard's Send form, including its `msg_id`. When the form
is not present, the TUI requests the Trigger tab or selected agent link
without leaving the current buffer. Typing can begin during the lookup;
Enter cannot send until the recipient is shown. Cancellation ignores any
late response. Read-only, disabled and missing forms do not send. The
normal POST path shows the resulting conversation or refusal.

### Neovim sources

`V` opens `nvim` directly on a private temporary file. On a procedure or
Harness the source is the current JavaScript or TOML draft, even from
the versions list. On a focused message area it is the message. `:wq`
returns changed text to the TUI and focuses the field. A `+ draft`
marker indicates a local versioned draft. Tab to the comment, Validate
or Save as usual. Reload retains the original `base` for conflict checks.
Leaving the page discards local edits. `Space v` forces read-only mode;
in a diff buffer this opens the diff. Enter on a writable text area
continues to honor `$VISUAL` and `$EDITOR`.

Context uses the replica's complete `state.md` block, not its preview.
Files uses the displayed lines without number gutters, starting at the
cursor line, with LF after each line. A cut file is named `TRUNCATED-…`;
binary files have no text. These snapshots use `-R -M` and have no
submission key. A selected list link (or Overview's Context tab) may
supply the source through one GET, never by activating a button. No VM
filesystem is mounted and no remote write is implied.

### Key hints

Content links and controls have Vimium-style labels like `[a]` or `[sd]`.
The list uses just the letters in a quieter color, without the brackets.
Type the letters directly or start with `f`; matching prefixes stand out
and Backspace shortens the prefix. A complete label selects its row and
acts like Enter, except a **button** only gets focus and waits for Enter.
Labels use `acdeimpstuvwxyz` and have equal length within the active
buffer (one letter up to 15, two up to 225, then three). The list and
inspector share labels. Esc cancels. `--print` has no labels.

### Requests

- A link is a `GET` of its path. A link to another site is not followed.
- A button sends its form as a browser does: the fields of the form
  (those inside it, and those that name it with `form`), the values the
  reader typed, a checked box, the button's own `name` and `value`, to
  the button's `formaction` or the form's `action`. A `post` form is a
  `POST` with `Origin` set to the dashboard's address, because fleetd
  takes a `POST` only from its own pages (`fleetd/auth.md`). The page
  fleetd redirects to is shown.
- A redirect to another site is the login of the proxy in front of fleetd.
  It is not followed, and no header is sent there.
- The page's stream is `<path>/stream` with the page's query, and
  `after=<seq>` for a list that follows (`fleetd/dashboard.md`, "Live
  updates"). Each `patch` event replaces, prepends to or removes the
  element with its id. `#live` says `live` while the stream is connected
  and `live: disconnected` when it is not. A stream that ends connects
  again after 3 s. A page with no stream (a 4xx) is left alone.

## Functions

- `render(markup, width, open, hints)` -> the page's lines, and the tags and
  classes the layout does not know. Pure. fleetd's tests call it.
- `run(args, io)` -> the exit code. The command.
- `layout`: markup to lines of styled text and the focus targets.
- `page`: a page's links, forms, stream address and patches.
- `layout/workspace` and `layout/records`: index routes, buffers, records and fields.
- `app`: workspace state, cursor, pickers, forms and history. No IO: an event in, effects out.
- `preview(markup, rows, cols)` -> the first interactive frame for fleetd's fixture audit.
- `net`: the dashboard over HTTP. `term`: the terminal and the loop.

## Invariants

1. `daffy-tui` has no code for a page: nothing in `crates/tui` names a
   dashboard path except `/stream`.
2. Every page of the audit's stress fleet
   (`dashboard-mocks/audit-pages.txt`) lays out at 40, 80 and 160 columns
   with no tag or class the layout does not know and no line wider than
   the terminal, with the key hints and without.
3. The layout's class list is the class list of `daffy.css`. A class the
   stylesheet gains fails a test in `crates/tui` until the layout has it.
4. No line of a layout is wider than the width asked for, from 20 columns.
5. What the reader typed, checked or opened is kept across local buffers,
   patches and `r` on the same URL. A form response clears submitted edits;
   navigating to another URL starts a new view.
6. A header or a token is sent only to the dashboard's own origin.
7. `daffy-tui` does not depend on `daffy-core`, and no other binary links
   it.

## Failures

Human output on stderr: `✗ <code>: <message>` and a hint on the next line.

| code | exit | when |
|---|---|---|
| `usage` | 2 | bad arguments, an address that is not an http URL, a header that is not `Name: value` |
| `not_a_terminal` | 2 | no `--print`, and stdin or stdout is not a terminal |
| `not_found` | 3 | `--print`: the page answered 404. The page is still printed |
| `dashboard_status` | 1 | `--print`: the page answered another 4xx or 5xx. The page is still printed |
| `dashboard_login` | 1 | fleetd's proxy sent the request to a login |
| `token_command_failed` | 1 | the token command failed or printed no single token |
| `fleetd_down` | 9 | no answer from the address |

In the browser a failed request is one line on the status line; the page
shown stays.

## Tests

- `crates/tui`: each component's markup gives its text (`layout/tests.rs`);
  the state machine with no IO (`tests/app.rs`); the command, the client
  and a whole session from the first page to quit against a stand-in
  dashboard (`tests/net.rs`, `tests/term.rs`).
- Invariant 2: `fleetd`, `tests::dash_stress`. Invariant 3:
  `vocab::tests::the_class_list_is_the_stylesheets`.
- `tests/workspace.rs` exercises source selection, read-only snapshots,
  draft re-entry and validation against the edited version. The automated
  suite does not require a locally installed Neovim or a live fleet.

## Config

None in a definition. The command's flags and the two environment
variables above.

## Not in scope

- A TUI as the primary way to use Daffy (`human/human-spec.md`).
- The mouse, images, and a chart's tooltips (each chart's table under
  "show table" has the numbers).
- The theme: the terminal's colors are the theme.
- Shipping `daffy-tui` in the VM images: it runs where the operator's
  terminal is.
