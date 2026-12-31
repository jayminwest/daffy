# fleetd/dashboard-design

## Purpose

The visual vocabulary of the dashboard: its tokens, layouts, components,
and one rule per kind of content for how it wraps. A page is built only
from these, so a value of any length stays readable at any width. It
also holds the page frame, the rules for text, and the charts.

`fleetd/dashboard.md` says what each page shows. This file says how it is
laid out. The artboards (`dashboard-mocks/`) give the look: fonts, colors,
borders. Where an artboard and this file disagree about how content of
real length behaves, this file wins (L1).

## Data

### Why

Measured on a live fleet on 2026-12-04 (52 pages at 390, 1024 and
1440 px; seed daffy-1fa65f): a 320 px side pane whose tables had 32 px
columns (`read` on 4 lines); event JSON in a box 72,312 px wide; a
Trigger page 26,306 px tall; 550 of 561 cells of a table broken inside
words at 1024 px. The artboards hold short values, so every one of these
pages matched its artboard. The rules below are written against the long
values.

Audited again on 2026-12-09 (129 screenshots of 20 pages at 1440 px in
both themes, 1024 and 390 px; plan pl-cb3707): the long values held, but
the page read as two designs. Tables, tiles and fieldsets were framed;
charts, Overview cells and key-value lists floated with no border. Gaps
inside a chart row (20 px) were wider than the space above a heading
(12 px). A number in a key-value list stood 900 px from its label. Of 144
timeline spans on the fleet page, 137 were `width="0.00%"`. A chart's
`show table` sat under its neighbor. "Surfaces", "Rhythm" and the chart
geometry rules below answer these.

### Tokens

Custom properties of `daffy.css`. A rule uses a token, never a literal
length, for spacing and for these widths: every `padding`, `margin` and
`gap` of `daffy.css` is a token, a `calc` of tokens, or `0` (the
login box's top margin is `--s5` × 3). Colors and fonts are those of
`dashboard.md`, "Theme and layout", unchanged; the tokens that charts
add are in "Chart colors".

| token | value | use |
|---|---|---|
| `--s1` | 2 px | inside a control |
| `--s2` | 4 px | cell padding, vertical; gap between a label and its control; inside a card, between its caption, plot and footer |
| `--s3` | 8 px | cell padding, horizontal; padding of a box and of a card; gap between blocks of one section; under a section heading |
| `--s4` | 12 px | gap between the cards of one row (charts, Overview cells, tiles); above the range line; page padding |
| `--s5` | 20 px | above a section heading; gap between panes |
| `--indent` | 2ch | the indent of monospace text: a JSON level, a log line's detail on a phone |
| `--measure` | 90ch | the widest line of prose |
| `--main-min` | 640 px | the least width of the main pane beside a side pane |
| `--side-min` | 400 px | the least width of a side pane |
| `--side-max` | 560 px | the most width of a side pane |
| `--prose-min` | 24ch | the least width of a prose column |

### Rhythm

Space says what belongs together. Three tiers, each wider than the one
inside it:

| tier | space | where |
|---|---|---|
| inside a card | `--s2` to `--s3` (4 to 8 px) | a card's padding (`--s3`); caption, legend, plot and footer of a figure (`--s2`); the blocks of a cell |
| between the cards of a row | `--s4` (12 px), both axes | `.row`, `.cells` and `.tiles` gaps |
| between sections | `--s5` (20 px) | above an `h2` (`h2` margin `--s5 0 --s3`); between panes |

The range line has `--s4` above and `--s2` under it. A chart row has
`--s2` above and `--s4` under it. An `h2` first in a pane or a card has
no margin above. No gap of a row is wider than the space above the
heading of its section.

### Surfaces

A card is a block framed as one thing: a stat tile, a chart's figure, an
Overview cell. Every card has a 1 px `--cell` border and `--s3`
padding, as the tile has had. The colors are those of `dashboard.md`,
"Theme and layout"; no surface is new.

| surface | markup | look |
|---|---|---|
| site bar | `header.hd` | `--face`, a 1 px `--edge` rule under it |
| chart card | `figure.chart` | `--alt`, 1 px `--cell` border, `--s3` padding; the `figcaption` ruled under (1 px `--rule`, `--s2` under the text) |
| plot well | the first `svg` of a `.plot.vbars`, `.plot.line`, `.plot.scat` | `--field`, 1 px `--rule` border: the marks sit recessed in the card |
| Overview cell | `.cells > *` | `--bg`, 1 px `--cell` border, `--s3` padding |
| mini chart | `.cells figure.chart.mini` | none of its own: its cell is the card, so no border, background or padding (no double frame); its plot keeps its well |
| tile | `.tile` | as now |

A ranked bar, a meter and a heatmap cell show their empty part in
`--track` and need no well. A mark in `--blu` keeps 3:1 contrast
against `--field` in both themes; `--grid` stays fainter than `--rule`.

### Type and widths

Type sizes stay 11, 12, 13, 15 and 16 px (small, text, `h2`, `h1`, the
header's name). Text is 12 px/1.4; on a phone 13 px. A table cell's
padding is `--s2 --s3` (4 px 8 px; it was 2 px 6 px) (L4).

Widths: `phone` is below 700 px, as now; `mid` is 700 to 1083 px, where
panes stack. Two panes stand side by side
only when both minimums fit: from 1084 px
(`--main-min` + `--side-min` + `--s5` + the page padding). Below that
the side pane goes under the main pane at full width. This comes from the
minimums through `flex-wrap`; no second breakpoint is written.

### Content kinds

Every value a page shows has one kind. The kind sets the wrapping; a page
never sets `white-space`, `overflow-wrap` or a width itself.

| kind | examples | class | rule |
|---|---|---|---|
| identifier | tool name, field path, sha, seq, version, address, agent name, model id, event kind | `id` | Monospace. Never breaks inside. In a table it sets its column's width. An identifier of more than 48 characters shows its first 47 and `…`, with the whole in `title`; on its own detail page it is whole. |
| number | count, tokens, cost, bytes, percent, duration | `num` | `font-variant-numeric: tabular-nums`. Right-aligned in a column of a data table only; in a key-value list (`dl.kv > dd.num`), a tile or a line of text it starts at its box's left, beside its label. Never breaks, its unit with it. |
| time | timestamp, age | `time` | Never breaks. |
| label | a `th`, the key of a key-value list, a legend | `th` or `dt` | Never breaks above the phone width. |
| status | `IDLE`, `ok`, `granted`, `delivered` | `st` | One word or two; never breaks. The color classes of `daffy.css` (`grn`, `amb`, `red`, `gray`) apply. |
| prose | description, message body, alert text, comment, role | `prose` | Wraps at words (`overflow-wrap: break-word`), keeps its line breaks (`white-space: pre-wrap`), at most `--measure` wide, at least `--prose-min` in a table. Past `dashboard.clamp_lines` lines it is clamped ("Clamp"). |
| code | TOML, `state.md`, a file, a diff, an envelope, a command, a path, a URL | `code` | Monospace, `white-space: pre-wrap`, `overflow-wrap: anywhere`. Never scrolls sideways. |
| structured | an event, a blob, a tool schema, any JSON | the JSON view | "JSON view". |

`overflow-wrap: anywhere` is for code only. On a table cell of another
kind it makes the cell's least width one character, and the table then
gives the column that width: the cause of the 32 px columns.

A value that is JSON is structured wherever it appears, also inside a
prose cell (an alert text that carries a provider's JSON answer).

### Layouts

| layout | markup | rule |
|---|---|---|
| page | `body > header, main` | One column under the frame ("Page frame"). `main` never scrolls sideways. |
| stack | blocks in `main` or in a pane | Blocks of one section are `--s3` apart; a heading has `--s4` above it. |
| two panes | `.cols > .grow, .cols > .fix` | Main and side, 2 : 1: `.grow` grows twice as fast as `.fix` (`flex: 2 1 var(--main-min)`, `flex: 1 1 var(--side-min)`). `.grow` is at least `--main-min`, `.fix` between `--side-min` and `--side-max` (at 1440 px about 520 px); `--s5` between. Side by side only when both fit, else stacked, main first, each the whole width. |
| cells | `.cells` | The Overview's grid: as many columns of at least 420 px as fit, one on a phone; `--s4` apart both ways. Each cell is a card ("Surfaces"). |
| chart row | `.row > figure.chart` | Twelve columns, `--s4` apart both ways; a figure spans 3 to 12 of them (`data-span`). The figures of a row end level: a plot grows to fill its figure. The figures of a line share their tracks (caption, legend, plot, what follows the plot, footer: `grid-template-rows: subgrid`), so their plots start level where only some have a legend, and their footers line up. A figure's detail table is in its own footer ("Charts"); a figure whose table is open takes the whole row (`figure.chart:has(> details.more[open]) { grid-column: 1 / -1; }`), and dense placement keeps the closed ones level above or below it. No figure stands alone on a line beside empty columns (but beside a figure whose table the reader opened): from 1084 px `chart::row` packs the spans into lines of twelve and widens the last figure of a short line to fill it (a row of one figure spans 12); at `mid` every figure spans 6, two a line, and the last of an odd count (`.row > .chart:last-child:nth-child(odd)`) the whole line, but in a row with a heatmap, whose names and days need the width, each figure takes the whole line; on a phone each the whole line. |
| tile row | `.tiles` | `--s4` apart. From 1084 px as many of at least 170 px as fit; at `mid` three a line (six tiles are 3 × 2); on a phone two. |

What a side pane may hold: short reference blocks only: a key-value list,
a table of at most three columns, a fieldset. Each must be able to stay
under one viewport (900 px) with the stress fixture's data. A block that
can grow without bound (a version list, `state.md`, a file, a log, a
table of messages) is in the main pane or on a page of its own (L2). A
page whose side pane would be empty has one column. A long reference
most readers skip ("Definition fields") is folded (`details.more`) in
the main pane, not set beside it. A short block beside a long one
leaves a void as tall as the difference, so a page whose only side
block is short and whose main pane is long puts that block above the
long one, in one column (`/inbox`'s "Waiting by agent" above its
items; a run's passes above its journal; Model's tables under Running
beside Budget).

### Components

A page uses only these. Each is one builder of the `ui` module
(`crates/fleetd/src/features/dashboard/ui/`), the only code that writes
their markup and class names (L6). "Extreme" is the stress fixture's
value ("Stress fixture").

| component | use it for | markup | with extreme content | phone |
|---|---|---|---|---|
| data table | rows of one sort | `div.tbox > table.g`, a kind class on each `td`; a column of the rows' checkboxes of one form has in its head a checkbox (`data-all`, `hidden` until `dash.js` shows it) that selects them all | A `bad` row's first cell has a 3 px `--red` left edge beside the `--badrow` tint (on a phone, a `stack` row's). Columns of kind identifier, number, time and status keep their width. The prose and code columns share the rest, each at least `--prose-min`. If the kept widths and the minimums do not fit, columns marked `wide` are dropped, in the order the page gives; then the table scrolls sideways inside its `.tbox`. | `wide` columns hidden; cells may wrap at words; no sideways scroll of the page. A table whose kept cells cannot share the width (an action beside a long name and a text) is `stack`: each row is a block, its short cells one after another and wrapping between cells, then its prose and code each on a line of its own; no heads row: each cell after the row's first starts with its column's head in gray (`data-head`), but a cell holding a button. A row's button ends its first prose or code line (not a `wide` one), centered on it, not a line of its own; a row with none keeps its button among its short cells. |
| key-value list | the fields of one thing: a summary, "Definition fields", a file's details | `dl.kv > dt, dd`, an optional `dd.note` | A value starts at its column's left, a number too (`dd.num`: left, tabular). Label and value side by side when the label column (the widest label, at most 40% of the list) leaves the value 24ch; else the value goes under its label. The value has its own kind; a prose or code value (an `identity`) is clamped at `dashboard.clamp_lines` lines, or as many × 100 bytes, as prose is ("Clamp"), never at a code block's four times that. A note (an owner spec, a default mark) is small and gray under the value, never a third column. | Value under label. |
| prose block | one text outside a table | `div.prose` | Clamped. | Same. |
| code block | one text of kind code | `pre.code` | Wraps. Past `dashboard.clamp_lines` × 4 lines it is clamped, but an editor (`textarea`) and a file's own page never are. A preview of a text with a place of its own (Trigger's last envelope, its event; Context's `state.md`, its file) is clamped as a prose value is, past `dashboard.clamp_lines` lines. | Same. |
| JSON view | one JSON value | `div.json` ("JSON view") | Long values collapsed. | Same. |
| log block | log lines | `div.log > div.ln`, a grid: time, seq, kind, source if any, detail; `div.day` between days | The first columns keep their width (the kind column as wide as the longest event kind of `core/log.md`, whole, never cut with `…`); the detail wraps inside its own column. No sideways scroll. The text of a line is still `daffy log`'s (`dashboard.md`, "Log lines"). When the lines span more than one UTC day, `div.day` (the date, `2026-12-08`, kind time; bold, a 1 px `--rule` above) comes before the first line of each day. A line of an error is `ln bad` (the `--badrow` tint), of a warning `ln warn`. | Detail under the first columns, indented `--indent` (2ch); a 1 px `--rule` hairline between lines, each of which now takes two or more. |
| text block | lines of plain text with columns of their own (a run's log) | `div.log > div.ln > span.code`, the time in `title` | Each line as it is, wrapped anywhere past the box; an error line red, a marker of lines left out bold red. No sideways scroll. | Same. |
| notice | a state the reader must act on or must not miss: an alert, a hold, a refusal | `div.box`, `.box.note`, `.box.alert` | Its text is prose. It is the first block under the tabs, above the charts. | Same. |
| status line | a fact about the page's subject that needs no action (what woke the agent, where the request is built from) | `p.status` | Plain text, no box and no color. Under the tabs, above the range line. | Same. |
| stat tile | one number of a summary, with its mark | `div.tiles > div.tile`: label, value, then a meter (its limit one gray line under it: `of $100.00 budget`), a segmented bar or one gray line; an action behind `details` | A card. As many tiles of at least 170 px as fit a row; three a row at `mid`. The value is 16 px. A tile holds one number: a second number is a second tile. An action of the number (set the budget, turn the kill switch on) is closed until asked for; open, its tile takes the whole row. | Two a row. |
| filter bar | a choice among many values | `form.filters`: a checkbox a group, the text field, the button, then `details` with every value under its group | At most eight groups in the row. A group's `title` lists its values. | Wraps between groups. |
| form bar | controls of one action | `form.bar` or `div.bar` | Wraps between controls, never inside a label. | Controls at least 40 px high. |
| fieldset | a group of actions with a legend | `fieldset > legend` | | Full width. |
| editor | a source to edit: a definition, a procedure | `textarea.editor` in its form | As wide as the form, monospace, 34 rows, no spelling check. | Same. |
| clamp | a long prose or code value | `details.more > summary` | "Clamp". | Same. |
| pager | more rows than a page | `p.pager` with `older` and `newer` links | "Paging". | Same. |

Zebra rows (`table.g.zebra`) are for a data table of more than three
rows, never for a key-value list. An empty table is one gray line of
prose ("No grants."), not an empty grid. An absent value is `-` in gray.

### Clamp

A prose value of more than `dashboard.clamp_lines` rendered lines, or
more than `dashboard.clamp_lines` × 100 bytes, shows its first
`clamp_lines` lines (cut at a line break or a word), then
`<details class="more">` whose summary is `show all (4.1 KB)` and whose
body is the whole value. In a data table a prose value shows a third
of that (`clamp_lines` / 3 lines, or as many × 100 bytes), so that a
page of `dashboard.page_rows` messages stays under ten screens; its
`show all` holds the whole value. Nothing is left out of the page: a clamp hides,
it does not truncate. A value the server truncates (a file past
`dashboard.file_max`) says so in words with both sizes, as now.

### Paging

A table whose rows hold prose (Trigger's messages, the inbox pages,
alerts) and a version list show `dashboard.page_rows` rows a page, newest
first, with a pager (`?before=<key>`, as the log's; Trigger's messages
`?msg_before=<key>`, its items having `?before=`; each pager's links keep
the other's key and the page's `?days=`). A log block keeps
`dashboard.page_events`. The pager says how many rows there are in all.
The fleet inbox (`/inbox`) lists every agent's waiting items oldest
first and pages by `?skip=<n>`: its rows come from many replicas, so an
offset is the page's key. A smaller `dashboard.page_events` also caps
`page_rows`.

### JSON view

Rendered by the server from the parsed value; no script (L3).

- An object is its keys, one a line, indented `--indent` (2ch) a level; a key is an
  identifier. An array is its items with their index. A scalar is on its
  key's line: a number or `true`/`false`/`null` as written, a short
  string in quotes.
- A string with a line break, or of more than 120 characters, is a text
  block under its key: its real lines, kind code, with the label
  `text, <size>`.
- A string that parses as a JSON object or array is shown as that value,
  nested, with the label `JSON in a string`.
- A value whose rendering is more than `dashboard.json_collapse` bytes is
  closed in `<details>`; its summary says what it is and its size
  (`text, 6.1 KB`; `array, 15 items, 9.2 KB`). The top level and a value
  under that size are open; on an event's page the values under the top
  level (its payload) are open too, theirs closed past the size. JSON
  in a prose value (an inbox item's `Result: {...}`), in a data table
  too, is also closed when it takes more than `dashboard.clamp_lines`
  lines open, one line per entry: a small object stays open.
- A key is in the text color, a string `--grn`, a number `--blu`,
  `true`/`false`/`null` `--amb`; each nested level has a 1 px `--rule`
  guide down its left.
- A blob (`core/log.md`) that parses as JSON is shown the same way under
  its hash and size; any other blob as a code block.
- Under the view, `<details class="raw">` with the summary `raw JSON
  (<size>)` holds the exact text as stored, in a code block, for copying.
  For an event that is the pretty-printed event of M4.
- A value that does not parse is a code block, with a notice that says
  so.

### Page frame

The frame has three layers. Each has its own look, so that a reader
never sees two menus of one kind (L13).

| layer | markup | holds | look |
|---|---|---|---|
| site bar | `header.hd` | the fleet name (a link to `/`), the menu, then the host, the time, `live`, the theme link, the user, sign out | A filled band (`--face`) as wide as the page. A menu item is a plain link. The item of the page shown is bold and not a link; on a page under an agent no item is marked. The right group is gray. A 1 px `--edge` rule under the band. |
| title line | `h1` | the breadcrumb as links, then the name of the thing, its status, its role | The breadcrumb has normal weight and the name is bold. Status and role are 12 px. |
| tabs | `nav.tabs > .tab` | the pages of one agent, child or procedure | Boxed tabs on a rule. The tab of the page shown (`cur`) is open to the page, bold and not a link. |

- A page has one mark of "you are here" in each layer at most, and no
  two layers mark it the same way.
- A count is a badge (`.count`) beside its link. A count of zero has no
  badge. A value that is not a count (a version) is gray text.
- A menu or tab link keeps the link color after a visit.
- Below the phone width the site bar and the title line wrap. The tabs
  stay one line: `nav.tabs` scrolls sideways inside itself
  (`flex-wrap: nowrap; overflow-x: auto`), its tabs in their order, never
  two lines of folder tabs. Nothing else of the frame scrolls sideways. A word
  wider than its line in `main` breaks there (`.hd + main`, the site
  bar's sibling).

### Text

Rules for every word a page shows (L11). A chart is where they are
broken first.

1. Every word carries value. A sentence that says what a title, a
   column head, a legend or the marks already say is removed. A page does
   not explain itself: why a block exists is in a spec.
2. A value is shown once in a component. A chart does not give a number
   in a label and again in its legend. A detail table is under a chart
   only when the page shows those rows nowhere else.
3. A title names the measure. It names the unit when the marks do not,
   and the window when it is fixed (`Last 50 model calls`). The page's
   range is said once, on the range line, not in each title.
4. A legend is there for two or more series, never for one. It names
   each series and holds no number.
5. A note is at most four words and says only what the marks cannot: the
   scale (`square-root scale`) or the order (`x: step order`).
6. A block with nothing to compare is not drawn: a breakdown with one
   category, a line with one point. A block with no data is one gray
   line.
7. The blocks of a row end level. No block stands more than half empty
   beside its neighbor: the short one grows, or moves.

### Charts

A chart is a component like the others: markup from a `ui` builder,
drawn by `daffy.css`, with no script and no library (L8). `dashboard.md`,
"Charts", says which chart is on which page and where its values come
from.

The frame is `figure.chart`, a card ("Surfaces"): a `figcaption` (the
title, a note if rule 5 needs one), a legend if rule 4 needs one, the
plot, and the footer. The footer is the detail table, if rule 2 allows
one, in a clamp (`details.more`, summary `<title>: show table (n rows)`),
the figure's last child: a table belongs to its chart and is never placed
apart from it. Closed, the footer is one line in every figure of a row
that has one, and the plots grow, so the figures still end level (rule 7);
open, its figure takes the whole row ("Layouts", chart row), so it
stretches no figure beside it, and the table in it is at most
`--measure` wide. The detail table has a row a slot and a column a series; past
four series it is narrow, so it fits a phone: the slot, its total, and its
parts largest first in one prose cell (`chat 4, cli 2`). On the Overview it is `figure.chart.mini`: one caption line
and the plot, nothing else, framed by its cell ("Surfaces").

Axis labels, legends and numbers are HTML text with their content kind.
The marks of a plot are one `svg` that stretches to its box
(`preserveAspectRatio="none"`, `vector-effect: non-scaling-stroke`). A
mark's place and size are SVG attributes and its color is a class: the
module writes no `style` attribute, which the page's
`Content-Security-Policy` (`fleetd/auth.md`) would block (L9).

| chart | use it for | with extreme content | phone |
|---|---|---|---|
| columns | a count per day or per call; stacked for the parts of a whole; a count per bucket (`vbars cat`: age buckets, at most 8) | Three y labels: 0, half, and a round top. The top of a count is even, so that its half is whole: below 10 the least even number at or above the largest value, from 10 the least of 1, 2, 4 or 5 times a power of ten (23 has the top 40, the half 20); a top of 1 has the labels 0 and 1 only. No count label is fractional (no `12.5`). The top of bytes is binary (a power of two of KB, so `256 KB`, `512 KB`, `1 MB`); of USD and others 1, 2 or 5 times a power of ten. At most 7 x labels, each centered under its column's slot; fewer when they are long, as many as fit 50 characters with 2 between them (the narrowest plot that shows them all, half a row at 700 px), so `step 11612` has at most 4. A column is at most 24 px wide; one that is not zero is at least 1 px high. That floor raises the whole column: its parts keep their shares of it, the floor is never added to one part. A red mark under a column is a failure. | At most 4 x labels, but every label of a `cat` plot. A label is shown whole or hidden whole (`wide`), never cut (`step 1000` for `10009`). |
| ranked bars | a count per name | Each bar on its `rect.track`, the whole of the scale in `--track`. Largest first. At most 12 rows; the title then says `top 12 of n`. The name is an identifier, the count a number. Parts (ok, failed) stack in the bar. A track is at least 64 px long; a bar that is not zero is at least 1 px long. That floor raises the whole bar: its parts keep their shares of it. | Same. |
| heatmap | a count over two axes: agent by day, weekday by hour | A `table`; a cell's class is one of six steps (`h0` to `h5`) of one hue over the surface. The scale is square-root when the largest value is over 20 times the median, and the note says so. One row an agent. Under the table a scale ramp (`div.ramp`: `0`, the six steps `h0` to `h5`, the largest value). A column label is centered over its column, as a columns chart's under its slot, so a heatmap and a columns chart of the same days line up. The columns are equal at every width: a label sizes no column, and each row (the head's too) ends in an empty cell that takes what the browser's rounding of the columns leaves over (it gives it to a row's last cell). | At most 4 column labels. A row name of more than 20 characters is cut there with `…`, the whole in `title`. |
| timeline | spans and events on one time axis | One lane per agent or per kind of event. A span of any length above zero is at least 2 px wide at every width: its `width` is never written as `0` or `0.00%` (enough decimals that it is above zero), and it is drawn with a 2 px `non-scaling-stroke` of its own color (1 px past each edge), which a percent cannot shrink. Kinds differ by shape (bar, thin bar, dot, ring, square, tick) before they differ by color; a kind's legend swatch is its shape in its color. Day lines are 00:00 UTC. | A lane name of more than 20 characters is cut there with `…`, the whole in `title`. |
| line | one value in step order | One series. A vertical rule marks an event (a compaction). The last value has a label. | Same. |
| scatter | two measures of one step | One hue, half opaque, so that density shows. A dot is inside its plot: the plot is inset by the dot's radius, and the well clips nothing. | Same. |
| segmented bar | the parts of one whole, now | A part shows its percent when it is 28 px wide or more. | Same. |
| meter | a value against a limit | Amber from 80% of the limit, red from 100%. The empty part is `rect.track`. The meters of one block stand in `div.meters`: their labels are one column, so their bars start level. | Same. |
| spark | a series in a table cell | No axis and no label. The last column is `--blu`, the others `--rule`. | Hidden (`wide`). |

- One y-axis. Two measures of different scale are two plots on one x,
  one above the other, never two axes.
- Every mark has a `title`: its exact value, its time, its name. That is
  the hover. A mark that stands for one event links to the event's page.
- A page with charts has one range line: `Charts: last 14 d | all`, the
  query `?days=<n>` or `?days=all`, 14 by default (L14). A chart of a
  fixed window (now, the last 50 calls) says so in its title and ignores
  the range. A day is a UTC day.
- Charts stand in a chart row ("Layouts"), above the tables of their
  page (L12).

### Chart colors

Theme colors first. `--blu` is the measure. `--gray` is the neutral part
(deferred, down). `--red` and `--amb` are status only: failed or alert,
paused or near a limit. Most charts need nothing else.

A categorical hue is for the identity of a series, when two or more
parts of a whole have no order: the kind of token, the source of an
inbox item, the actor of an event, the part of a request. There are
eight (L10):

| token | dark | light |
|---|---|---|
| `--k1` | `#338ced` | `#257de0` |
| `--k2` | `#e76624` | `#f47230` |
| `--k3` | `#00a888` | `#00b894` |
| `--k4` | `#d28e05` | `#f2a600` |
| `--k5` | `#e24d8b` | `#ee7fac` |
| `--k6` | `#0aac23` | `#008a17` |
| `--k7` | `#9887ef` | `#6a4ce2` |
| `--k8` | `#eb6263` | `#ec4647` |

- A hue belongs to the entity, not to its rank, and is the same on every
  page:

  | series | `k1` | `k2` | `k3` | `k4` | `k5` | `k6` | `k7` | `k8` |
  |---|---|---|---|---|---|---|---|---|
  | token kind | cache read | cache write | input | output | | | | |
  | inbox source | system | cli | tool | timer | chat | dashboard | subsession | subagent |
  | actor | dashboard | operator | cli | agent | fleetd | | | |
  | request part | tools | identity | state | handoff | tail | envelope | | |

- A ninth series is not a ninth hue: the smallest fold into `other`.
- Agents never take a hue: a fleet has more than eight. A chart by agent
  is rows (heatmap, timeline).
- Text never takes a series color. A legend's swatch carries it.
- The eight were checked for separation under color-vision deficiency
  against both surfaces. On the light surface some have low contrast,
  which is why a legend and a detail table or `title` always go with
  them.

Two neutral tokens: `--grid` (`#2a2a2a`, light `#e7e7e7`) for the grid
lines of a plot, `--track` (`#242424`, light `#ececec`) for the empty
part of a meter and an empty heatmap cell.

### Class vocabulary

The classes the `ui` module may write. A class not in this table, in
"Content kinds" or in "Components" is not in `daffy.css`. `daffy-tui`
lays the same classes out in a terminal (`tui/tui.md`): a class added
here is added to `crates/tui/src/vocab.rs` and, if it changes what a
reader sees, to the layout.

| class | on | meaning |
|---|---|---|
| `hd`, `menu`, `meta`, `crumb`, `tabs`, `tab`, `cur`, `count`, `range`, `login` | page frame | "Page frame"; `range` is the range line |
| `row`, `chart`, `mini`, `legend`, `plot`, `yax`, `xax` | chart row, figure | "Charts" |
| `vbars`, `hbars`, `heat`, `tl`, `lane`, `line`, `scat`, `seg`, `meter`, `spark` | a plot | one per chart of "Charts": columns, ranked bars, heatmap, timeline and its lanes, line, scatter, segmented bar, meter, spark |
| `cat` | `.plot.vbars` | columns of buckets, not of time or steps: every x label shown at every width |
| `track`, `ramp`, `meters` | `rect`, `div` | the empty part of a ranked bar or a meter (`--track`); the heatmap's scale ramp; the meters of one block, labels in one column |
| `h0` to `h5`, `k1` to `k8`, `mw`, `mb` | a mark, a swatch | heatmap step; categorical hue; meter at 80% and at 100% |
| `cols`, `grow`, `fix`, `cells` | layouts | "Layouts" |
| `tbox`, `g`, `full`, `zebra`, `stack` | data table | scroll box; grid table; full width; striped; rows as blocks on a phone |
| `id`, `num`, `time`, `st`, `prose`, `code` | `td`, `dd`, `span`, `div`, `pre` | content kinds |
| `kv`, `note` | `dl`, `dd` | key-value list |
| `json`, `raw` | `div`, `details` | JSON view |
| `log`, `ln`, `day` | log block | `day`: the UTC date before the first line of each day |
| `box`, `note`, `alert` | notice | |
| `status`, `tiles`, `tile`, `filters` | status line, stat tiles, filter bar | "Components" |
| `bar`, `action`, `danger`, `editor` | forms | `editor`: the source textarea |
| `more`, `pager` | clamp, folded block, pager | a folded block: a reference most readers skip ("Definition fields"), one line until opened |
| `bad`, `warn` | `tr`, `div.ln` | row state: an error, a warning |
| `grn`, `amb`, `red`, `redb`, `blu`, `gray`, `small`, `add`, `del` | any | color and size |
| `wide`, `narrow` | any | hidden on a phone; shown only on a phone |
| `hd-brand`, `ver` | page frame | site bar brand+version group and version badge (`<semver>-YYYY-Mon-DD`) |
| `fb-btn`, `fb-modal`, `fb-head`, `fb-head-left`, `fb-close`, `fb-form`, `fb-field`, `fb-status`, `fb-foot`, `fb-cancel`, `fb-send`, `ok`, `err` | feedback modal | topbar Feedback button and `<dialog>` submission modal (`daffy-6995c2`) |
| `chat-shell`, `has-side`, `chat-main`, `chat-side`, `chat-switcher`, `chat-switcher-cur`, `chat-switcher-hint`, `chat-switcher-panel` | `/chat/*` layout | workspace grid shell, optional room members pane, and mobile switcher drawer (`daffy-7aad04`) |
| `chat-nav`, `chat-nav-head`, `chat-nav-brand`, `chat-nav-new`, `chat-nav-sec`, `chat-nav-title`, `chat-nav-list`, `chat-nav-item`, `active`, `unread`, `chat-nav-empty`, `chat-nav-av`, `lg`, `chat-nav-hash` | `/chat/*` sidebar | persistent DM/room navigation sidebar and row states |
| `chat-head`, `chat-head-id`, `chat-head-hash`, `chat-head-title`, `chat-head-sub`, `chat-head-actions`, `chat-back-link`, `chat-error-banner` | `/chat/*` header | sticky conversation header, back link, unread controls, and error banner |
| `chat-feed`, `chat-empty`, `chat-empty-title`, `chat-empty-hint`, `chat-msg`, `is-root`, `chat-avatar`, `chat-msg-col`, `chat-msg-head`, `chat-sender`, `chat-role-tag`, `op`, `ext`, `chat-time`, `chat-msg-actions`, `chat-thread-link`, `chat-redact`, `chat-redact-pop`, `chat-thread-divider`, `chat-body`, `chat-redacted`, `chat-purge-note` | `/chat/*` feed | scrollable message feed, anchor root row, role tags, hover actions, and Markdown prose |
| `chat-attachments`, `chat-att-img`, `chat-att-file`, `chat-att-size` | `/chat/*` attachments | inline image preview and downloadable file cards |
| `chat-composer-wrap`, `chat-composer`, `chat-composer-input`, `chat-composer-files`, `chat-composer-bar`, `chat-composer-left`, `chat-attach-btn`, `chat-composer-hint`, `chat-send-btn` | `/chat/*` composer | elevated bottom message composer, attachment chip tray, and submit controls |
| `chat-index-body`, `chat-dir-grid`, `chat-card`, `chat-dir-list`, `chat-dir-row`, `chat-dir-sub`, `chat-form-row`, `chat-member-checks`, `chat-member-list`, `chat-create-card` | `/chat` directory and members | directory cards, create-room form, and room member editor |

The page classes `mono`, `w`, `r`, `c` and the log line's `wrap` are
gone: a value's kind sets its class. These go away as pages move to
the components: every rule of `daffy.css` whose selector names a page's id
for layout (`#summary td`, `#file-meta td.w`). An id stays in the
markup where a live patch, a link or a test targets it.

### Settings

Fleet settings, as `dashboard.page_events` (`dashboard.md`, "NixOS
options"); each is a fleetd flag the NixOS option sets.

| setting | NixOS option | fleetd flag | default | meaning |
|---|---|---|---|---|
| `dashboard.clamp_lines` | `daffy.fleet.dashboardClampLines` | `--dashboard-clamp-lines` | `12` | lines of a prose value shown before `show all`, 3 or more (a table cell: a third) |
| `dashboard.page_rows` | `daffy.fleet.dashboardPageRows` | `--dashboard-page-rows` | `50` | rows a page of a table that holds prose, and of a version list |
| `dashboard.json_collapse` | `daffy.fleet.dashboardJsonCollapse` | `--dashboard-json-collapse` | `1KB` | a JSON value larger than this is closed |

A builder takes no setting from its page: every dashboard request, and
the live stream it opens, renders with the fleet's values.

### Stress fixture

The fixture fleet the layout audit renders (`cargo xtask dash-audit`,
seed daffy-78449c). Its values are the live extremes of 2026-12-04, so
that a page that passes on it passes on a real fleet:

| data | size |
|---|---|
| enabled tools | 15, names to 16 characters, descriptions to 600 |
| definition | 60 fields; one value of 9 KB on 40 lines; a model id of 25 characters |
| definition versions | 166, each with a comment to 80 characters |
| event payload | 10 KB: a string of 6 KB with line breaks, a string that is a JSON array of 15 objects |
| blob | 18 KB of JSON on one line |
| inbox items | 300; markdown bodies to 4 KB; addresses of 40 characters; the newest a procedure's notice with a result of 6 KB of JSON on one line |
| files in view | 14 (more than the ten Context lists), paths to 100 characters, some `stale` |
| alert text | 2 KB with a JSON body |
| model calls | 50, pm's at 5-digit steps (`step 11612`); one more of pm's refused with no model named |
| children | 60, each log starting as `agentd init` starts one (an empty `state.md`, the Init compaction with no handoff); the pages of one (sub-1001): Overview, Context, Model, Trigger, Tools, Harness, Log |
| chart range | 39 days; one day 100 times the median; an agent with no step; the fleet's first event 43 days back, so `?days=all` spans 44 days |
| compactions in range | 5 among the model steps (2 in the default 14 days): a rule each on the request-bytes line |
| inbox sources | 8 |
| agents | 30 |
| models in range | 1 for one agent, 3 for another |
| log detail | to 400 characters |
| `state.md` | 6 KB |
| procedure | one, a name of 38 characters: 40 versions of a 200-line source, comments to 80 characters; 70 runs (one failed with an error of 1.5 KB, 68 queued); run 1 with 12 steps (one result of 6 KB), an agent call, 120 console lines to 400 characters, a result of 3 KB and an earlier epoch, so its call has a try of each epoch, each with 30 model calls and a log that starts as a child's; pages: list, editor, runs, run, call log, call event, call Context, Model, Tools |
| kill switch | on for the pages of the tag `killed` (`/ killed`: the kill-switch tile's form open), rendered after the others |

## Functions

- The `ui` module's builders, one per component. A page gives data and
  each value's kind; the builder escapes, picks the markup and the
  classes. No builder takes a class name or a style from a page.
- `ui::json::view(value)` and `ui::json::blob(bytes)`: the JSON view.
- `ui::notice::{note, alert, error, status}(id, line)`: a notice and a
  status line; a `notice::Line` holds their text, escaped part by part.
- `ui::clamp(text, kind)`: "Clamp". `Kind::render` and, in a data
  table, `Kind::cell` give a value of a kind; prose that holds a JSON
  object or array (the whole text, or its tail after a lead such as
  `Body: `) shows that JSON as a JSON view, closed past
  `dashboard.json_collapse`.
- `ui::inline::opens(summary, body)`: a value that opens to its whole
  (`details`), as a catalog tool to its description and input schema.
- `ui::log::{LogBlock, TextBlock}`: the log block and the text block.
- `ui::inline::{link, titled, tone}`: a link, a value with its whole in
  `title`, a word in `grn`, `gray`, `amb` or `red`.
- `cargo xtask dash-audit [--url <base>] [--pages <file>] [--open] [--json]`:
  renders each page of `dashboard-mocks/audit-pages.txt` (or of
  `<file>`) from the stress fixture (or from a running fleet, with `GET`
  only and scripts off) at 390, 700, 850, 1024, 1150, 1280 and 1440 px in both themes and
  reports each breach of invariants 1 to 7, 11 to 15 and 17 to 24
  (seed daffy-5363d4 adds 17 to 22, daffy-f44342 23, daffy-a5a5c9 24), one a line:
  page, width, theme, selector, measure. Exit 1 on any. Not a gate (L5): it needs a Chrome, as `dash-shots`.
  `--open` measures each page that has a closed `<details>` (chart
  detail tables, clamped bodies, raw JSON) again with every one open and
  adds the breaches that pass alone finds, marked `opened` (JSON
  `"opened": true`) and counted apart; invariant 7 does not apply to
  that pass. Without it the run measures the pages as they load.
- Gate `check:dash-ui` (seed daffy-a34cf4): invariants 8 to 10 and 16.
  What the code does not meet yet is `budgets/dash-ui-budgets.json`,
  which only falls; `cargo xtask dash-ui --tighten` lowers it.
- The chart builders, one per row of "Charts" (seed daffy-2a82b6). A
  page gives the series, each with its name and its entity; the builder
  picks the scale, the labels, the hue, the `title` of each mark and the
  detail table.

## Invariants

On every page of the stress fixture, at 390, 700, 850, 1024, 1150, 1280 and 1440 px
(the widths between 700 and 1280 are where panes stack and tables drop
columns), in both themes:

1. The document is not wider than the viewport, and no box or text runs
   past its edge as drawn (not cut by a box that clips or scrolls). A box
   under `container-type` adds nothing to the document's width, so the
   first test alone misses it.
2. The only elements that scroll sideways are the `.tbox` of a data
   table, never below 700 px, and `nav.tabs`, only below 700 px.
3. No table cell and no `dd` shows fewer than 60 characters on three or
   more lines.
4. No value of kind identifier, number, time or status, and no label
   above 700 px, is on more than one line.
5. No code block, JSON view or log block is wider than its box.
6. A side pane is at least `--side-min` wide when beside the main pane,
   and not more than 900 px taller than it.
7. No page is taller than 12,000 px at 1440 px, but a file's own page and
   a JSON view the reader opened.

On charts and the frame, the same pages and widths:

11. No chart is wider than its figure, and no two axis labels overlap.
12. The figures of a chart row end level, with their footers closed;
    a figure with its footer open spans the whole row.
13. Every mark of a plot has a `title`.
14. A chart with one series has no legend; no figure holds a caption
    of more than one line above 700 px.
15. A page has at most one `cur` tab and at most one bold menu item,
    and never both.
17. Every mark of a plot whose value is above zero is drawn: a column
    at least 1 px high, a bar at least 1 px long, a timeline span at
    least 2 px wide. Each part of a stacked column is within 1 px of its
    share of the column.
18. Every `figure.chart` but a mini one in a cell, every `.cells > *`
    and every `.tile` has a 1 px border; a chart card's background is
    not transparent; the first `svg` of each `.plot.vbars`,
    `.plot.line` and `.plot.scat` has a 1 px border on `--field`. A
    `.cells figure.chart.mini` has no border.
19. Every chart detail table (`details.more` with a summary that ends
    `show table (n rows)` or `(1 row)`) is the last child of a
    `figure.chart`.
20. No x label is cut: each shown label's text fits its box. A
    `.plot.vbars.cat` hides no label at any width. Below 700 px
    `nav.tabs` is one line (every tab shares one top).
21. The text of a `dl.kv > dd` starts at the `dd`'s left edge (within
    1 px), a `dd.num` too.
22. The gaps of `.row`, `.cells` and `.tiles` are `--s4` both ways;
    an `h2` not first in its box has `--s5` above it ("Rhythm").
23. The columns of a heatmap are equal: the cells of its first row are
    within 0.5 px of each other's width ("Charts": a label sizes no
    column).
24. The plots of the figures on one line of a chart row start level
    (within 1 px), whether or not each figure has a legend ("Layouts",
    chart row: the figures share their tracks). A figure with no plot
    (meters, `None in range.`) has none to line up.

In the source:

8. Only `features/dashboard/ui/` writes markup: an element (`<table`,
   `<td`, `<th`, `<pre`, `<dl`, `<p`, `<a`, `<h1`, …) or a `class`
   attribute, and only it makes an `Html` (`Html(`, `Html::trusted(`).
   Until every page has moved, the count of such literals and
   constructions elsewhere in `features/dashboard/` is a budget that only
   falls. No builder of the module (a `pub` function that returns
   `Html` or `Self`) takes markup as a string: a string parameter named
   for markup (`body`, `pane`, `cell`, `form`, …) or put in its markup
   unescaped fails outright.
9. Every class the `ui` module writes has a rule in `daffy.css` and a row
   in this file; every class selector of `daffy.css` is written by the
   module.
10. `daffy.css` uses the tokens for every `padding`, `margin` and `gap`
    (an indent of monospace text is `--indent`, never a literal `ch`),
    and sets `white-space` and `overflow-wrap` only in the rules of the
    content kinds and the components.
16. No dashboard code writes a `style` attribute.

And, from `dashboard.md`: each page renders with no script (its
invariant 8); a clamp or a closed `<details>` leaves nothing out of the
page's HTML; a child page ("Child pages") has no form that writes and
no link to its parent's `state.md` or definition outside its `Read
only` lines (`dash-audit` runs `vm-live`'s check of it on the fixture's
child pages).

## Failures

| Failure | Behavior |
|---|---|
| A value fits no kind | The page author adds the kind or the component here and to `ui` in the same change. A page does not style it locally. |
| JSON does not parse | A code block of the text and a notice. |
| An identifier of more than 48 characters | Its first 47 and `…`, the whole in `title`. |
| A data table's kept columns do not fit | `wide` columns drop, then the `.tbox` scrolls. No cell breaks inside a word. |
| A chart has no data in the range | One gray line (`None in range.`), no empty axes. |
| A breakdown has one category | The chart is not drawn ("Text", rule 6). |
| More than eight series | The smallest fold into `other`. |
| `dash-audit` finds no Chrome | Exit 2 with the hint of `dash-shots` (`CHROME=<binary>`). |

## Tests

Each is a test of the `ui` module or of the audit.

1. Given a data table with an identifier column holding
   `spawn_subsession` and a prose column of 600 characters, in a side
   pane 400 px wide, then the identifier is on one line and the prose
   column is at least `--prose-min`.
2. Given a key-value list in a 400 px pane with the label
   `tools.bash.max_timeout` and a value of 9 KB on 40 lines, then the
   value is under its label, clamped, and `show all` holds every line.
3. Given an event whose payload has a 6 KB string with line breaks and a
   string that is a JSON array, when its page renders, then the first is
   a text block of real lines, the second a nested value labeled `JSON in
   a string`, both closed with their sizes, and the raw block's text
   parses to the same event.
4. Given an 18 KB JSON blob on one line, then the page shows it as a JSON
   view and nothing is wider than its box.
5. Given a message of 4 KB with markdown lists in the Trigger table, then
   its line breaks are kept, it shows `dashboard.clamp_lines` / 3 lines
   and `show all (4.0 KB)`.
6. Given 300 inbox items, then the page shows `dashboard.page_rows` rows
   and a pager that says 300.
7. Given a log line with a detail of 400 characters at 1024 px, then the
   detail wraps under itself and the block does not scroll.
8. Given a viewport of 1024 px, then a two-pane page is stacked, main
   first; given 1440 px, then the side pane is beside it and at least
   400 px wide.
9. Given the stress fixture, when `cargo xtask dash-audit` runs, then it
   reports nothing; given the fixture rendered with the `daffy.css` of
   0.1.0, then it reports the squeezed cells, the wide blocks and the
   tall pages of "Why".
10. Given a string literal with `<table` added to a page module, when
    `check:dash-ui` runs, then it fails and names the file, the line and
    the component to use; given a `ui` builder whose `label: &str` goes
    into its markup unescaped, then it fails and names the builder and the
    parameter.

11. Given a columns chart of 39 days at 390 px, then it shows at most 4
    x labels and none overlap.
12. Given a series whose largest day is 100 times the median, then the
    heatmap uses the square-root scale and its note says so.
13. Given an agent with one model in range, then the Model page has no
    "Steps by model" chart; given three, then it has one.
14. Given a chart with one series, then it has no legend; given nine
    series, then it has eight hues and `other`.
15. Given any page of the fixture, then its HTML holds no `style`
    attribute and no `script` that draws.
16. Given an agent's Context page, then the site bar marks no menu item,
    the title line reads Fleet, the agent, its status and its role, and
    one tab is `cur`; given a Trigger count of zero, then the tab has no
    badge.
17. Given a page with a notice, a status line and charts, then their
    order under the tabs is notice, status line, range line, charts.
18. Given 28 event kinds, then the log's filter bar shows six group
    checkboxes on one row at 1440 px, and every kind under `single
    kinds`.
19. Given a chart with a detail table, then its `details.more` is the
    figure's last child; given a row of two figures with the first one's
    table open at 1440 px, then that figure spans the whole row and the
    other keeps its height and its span.
20. Given a row of one figure of span 6 at 1440 px, then it spans 12;
    given three figures at 1024 px, then two share the first line and the
    third spans the second.
21. Given a timeline over 39 days with a span of 30 s, then the span's
    `width` is above zero and it draws at least 2 px wide at 390 px.
22. Given a stacked column of a quiet day (cache read 900, output 10, the
    busiest day 100 times that), then its output part is at most its
    share of the column plus 1 px.
23. Given a bytes series whose largest value is 400 KB, then the y labels
    are `0`, `256 KB` and `512 KB`; given counts whose largest is 23,
    then no y label is fractional.
24. Given a key-value list with `Steps` and a `num` value in a pane
    1,400 px wide, then the value starts beside its label's column, not at
    the right edge.
25. Given an agent page at 390 px, then its tabs are one line that
    scrolls sideways; given the inbox age chart (`vbars cat`), then every
    bucket label (`1d+`) is shown.
26. Given a log page whose lines span two UTC days, then a `div.day`
    with the later date stands before that day's first line.
27. Given the Fleet heatmap of 39 days at 1024 px or of 44 at 1280 px, then its columns are
    equal within 0.5 px, the first and the last too.
28. Given a chart row of two figures at 1440 px, the first with a legend
    and the second with none, then both plots start within 1 px of the
    same top.

## Config

No definition fields. The fleet settings are in "Data", "Settings". The
tokens are not settings: they are the design.

## Not in scope

- New fonts or a second look. The only colors added are the tokens of
  "Chart colors".
- A chart library, a canvas, or script that draws, zooms or filters a
  chart.
- A chart type not in "Charts": add its row here and its builder in the
  same change.
- Script for layout. `dash.js` keeps to live patches and the theme.
- Rendering markdown in a message. A body is prose with its line breaks.
- A syntax highlighter.
- Making `dash-audit` a gate: decided against for now (L5).
