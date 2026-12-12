# The compact tree grammar (`--tree-format compact`)

flashbrowse writes a tree in one of two grammars. They carry exactly the same
nodes, in the same document order, with the same action IDs and the same
states; they differ in how many characters that costs.

- `text` (the default since 1.8, and still the default in 1.9) is the grammar
  every earlier release wrote: a `Title:`/`URL:` header and one
  `Role: "name"` line per node.
- `compact` is the 1.9 grammar: role codes, the same decimal action IDs as
  the text grammar, and a one-space indent. On the 34 pages of the test fixture
  corpus it costs 13.7 percent fewer cl100k_base tokens than the text grammar
  for the same content (9,312 against 10,793).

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
  can announce itself the same way.
- **Indent.** One space per level of rendered depth. The text grammar uses two.
- **Role code.** One or two letters. See the table below. A role the table does
  not know keeps its own name behind a `?` (`?sectionheader`), so an unfamiliar
  role is readable rather than invented.
- **Action ID.** `#` followed by the decimal action ID, only on an actionable
  line: `#1` is the first element, `#10` is the tenth, `#36` is the
  thirty-sixth. The same number is what `--target`, `action_id` and every MCP
  action parameter take, so a caller never converts it.
- **Name.** The accessible name, unquoted and never truncated.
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
| `rg` | region | `dg` | dialog | `p` | paragraph |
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
recorded 1.8.2 baseline, or spends more tokens than that baseline. It does not
claim that every string appears exactly once; see the 1.9.0 entry in
`CHANGELOG.md` for what it can and cannot prove. `eval/bench-arms.mjs` compares the same pages against
Playwright and Puppeteer.
