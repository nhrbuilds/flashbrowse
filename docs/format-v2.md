# The compact tree grammar (`--tree-format compact`)

flashbrowse writes a tree in one of two grammars. They carry exactly the same
nodes, in the same document order, with the same action IDs and the same
states; they differ in how many characters that costs. That is not a claim
about good faith: `crates/flashbrowse-core/tests/compact_decode.rs` decodes
both renderings back to nodes and fails when they disagree, and it covers the
shape that used to disagree, a named container and a labelled list, which the
compact grammar dropped while its children stayed indented.

- `text` (the default since 1.8, and still the default in 1.9) is the grammar
  every earlier release wrote: a `Title:`/`URL:` header and one
  `Role: "name"` line per node.
- `compact` is the 1.9 grammar: role codes, the same decimal action IDs as
  the text grammar, and a one-space indent. On the 34 pages of the test fixture
  corpus it costs 13.7 percent fewer cl100k_base tokens than the text grammar
  for the same content (9,336 against 10,820).

Pick it per call, never by surprise:

```sh
flashbrowse open https://example.com --tree-format compact
flashbrowse dump https://example.com --format axtree-nested --tree-format compact
FLASHBROWSE_TREE_FORMAT=compact flashbrowse open https://example.com
```

MCP callers pass `tree_format: "compact"` on `browser_open`, `browser_snapshot`
and the other tree-returning tools. A server started with
`flashbrowse mcp --tree-format compact` uses it as the default.

## Layout

```
# fb2 | <url> | <title>
<indent><role-code>[ #<id>] <name>[ (<extras>)]
```

- **Header.** One line, `# fb2 | url | title`. The `fb2` marker is there so a
  parser can tell the grammars apart without guessing, and so a future grammar
  can announce itself the same way. A `|` or a `\` inside the URL or the title
  is escaped as `\|` and `\\`, so a reader that splits on unescaped separators
  gets exactly two fields back: the title `Docs | Acme | Home` renders as
  `# fb2 | https://acme.test/ | Docs \| Acme \| Home`. Newlines are written as
  `\n` in both fields.
- **Indent.** One space per level of rendered depth. The text grammar uses two.
- **Role code.** One to three characters, two for most roles and three for
  `tab` only. See the table below. A role the table does not know keeps its own
  name behind a `?` (`?sectionheader`), so an unfamiliar role is readable
  rather than invented. Paragraph text is reported as `t`, the code the
  compressor's own node carries; the `p` code appears only in the unpruned
  render (`--no-prune`), which prints the raw roles.
- **Action ID.** `#` followed by the decimal action ID, only on an actionable
  line. The ids are unique for the whole session and are never reused: a
  document keeps the ids it was given when it is left and returned to, and a
  new document gets the next block. The first element of a render is therefore
  not necessarily `#1` (three pages opened in one session print `#1`/`#2`,
  `#3`/`#4`, `#5`/`#6`). The same number is what `--target`, `action_id` and
  every MCP action parameter take, so a caller never converts it.
- **Name.** The accessible name, unquoted and never truncated. A name that
  contains a newline is written on one line with the newline as `\n` (and `\r`
  or `\u{...}` for the other control characters; a tab has already been
  normalized to a space by the accessibility layer), so a node never occupies
  more than one line and page text can never start a line that reads like an
  action line.
  A backslash in a name is written `\\`, and a name that starts with `#` writes
  that first character as `\#`, because the same position holds an action id:
  a page that names an element `#1 priority item` must not read as id 1. The
  escapes are reversible, which is the point of escaping the backslash: a page
  whose own text is the six characters `\u{7}` renders `\\u{7}`, while a page
  with a real bell character in it renders `\u{7}`.
  `flashbrowse_core::tree::unescape_name` reads a name back to its page text.
- **Extras.** A parenthesised, comma-separated list of state and value, exactly
  as the text grammar writes it: `(disabled)`, `(checked)`, `(value="Ada")`.

```
# fb2 | http://127.0.0.1:8098/forms.html | flashbrowse fidelity - forms
 h1 Form fixture
 t Name
 tx #1 Name (value="Ada")
 t Country
 cb #2 Country (value="Japan")
  op France
  op Japan (selected)
 ck #3 Subscribe (checked)
 g Plan
  ?legend Plan
  rd #4 Free
  rd #5 Pro (checked)
 t Notes
 tx #6 Notes (value="Initial note text")
 b #7 Save
```

That is the whole rendering of `crates/flashbrowse-core/tests/fixtures/forms.html`,
so it can be reproduced offline with the fixture server on port 8098.

## Outline annotations

With `outline: true` or `--outline`, both grammars keep the same structural
nodes and headings. A structural compact line carries `@sN` after its role
code, followed by exact subtree accounting:

```text
nv @s1 Primary (48 lines, 42 actions #1..#42, ~610 tok)
mn @s2 (1204 lines, 303 actions #43..#345, ~14800 tok)
 h1 Crate std
```

The text grammar writes the handle as `[sN]` before the role and spells out
`est. tokens`. `section: "s2"` and `--section s2` select the full subtree in
either grammar. The outline footer and `SnapshotMeta` count every omitted
line, visible-text line and actionable line; the session retains the complete
action map.

## Role codes

| code | role | code | role | code | role |
|---|---|---|---|---|---|
| `t` | text | `a` | link | `b` | button |
| `h1`..`h6` | heading (level) | `i` | image | `li` | listitem |
| `ul` | list | `r` | row | `c` | cell |
| `ch` | columnheader | `rh` | rowheader | `tb` | table |
| `tx` | textbox | `sb` | searchbox | `cb` | combobox |
| `ck` | checkbox | `rd` | radio | `sw` | switch |
| `nv` | navigation | `bn` | banner | `mn` | main |
| `ci` | contentinfo | `cp` | complementary | `fm` | form |
| `rg` | region | `dg` | dialog | `p` | paragraph (unpruned render only) |
| `tl` | toolbar | `tab` | tab | `mi` | menuitem |
| `mc` | menuitemcheckbox | `mr` | menuitemradio | `op` | option |
| `sl` | slider | `sp` | spinbutton | `pb` | progressbar |
| `hr` | separator | `g` | group | `gg` | generic |
| `cl` | clickable | `dr` | draggable | `tm` | term |
| `df` | definition | `vd` | video | `fr` | iframe |
| `fi` | file input | `dt` | disclosuretriangle | `sh` | sectionheader |
| `u` | url | `?name` | any role not listed above | | |

## What does not change

What both grammars keep:

1. every visible string appears at least once, in document order;
2. a string that is printed twice is a string the page shows twice, or a string
   the 1.8.2 grammar printed twice as well: the 1.9 duplicate removal only
   drops a sub-run whose text an ancestor prints in its own line;
3. every actionable node keeps a working action ID, in a form `act` and
   `target` accept unchanged;
4. anything omitted (a depth limit, a `target` scope) is stated in the output;
5. hidden text (`display:none`, `visibility:hidden`, `aria-hidden`) stays out.

A caller that parses the text grammar keeps working: `compact` is opt-in, and
the two grammars never mix inside one payload.

## Measuring it

`eval/token-gate.mjs` renders every fixture with both tokenizers and fails a
build that drops a visible string, carries more duplicate strings than the
recorded 1.8.2 baseline, or spends more tokens than that baseline. It counts a
string as still present when an ancestor's printed name carries it, and only
then: a name the page gave a node (`aria-label`) does not excuse the text inside
it, which is the rule the compressor follows. It does not
claim that every string appears exactly once; see the 1.9.0 entry in
`CHANGELOG.md` for what it can and cannot prove. `eval/bench-arms.mjs` compares the same pages against
Playwright and Puppeteer.
