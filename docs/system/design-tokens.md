# Zode design tokens (Deep Black)

Single source of truth for the Deep Black redesign: colours, type, sizes, theme-key values and the artboard to crate map. Later phases read this file instead of the design canvas.

- Source: the Design canvas `Zode IDE — bộ màu mới` (43 artboards: 21 Dark, 21 Light, plus `AppIcon`). Every `project/<Name>.dc.html` was read, Dark and Light.
- Check done: every Dark colour in every artboard maps 1:1 to one Light colour (scripted pair comparison over all 21 Dark/Light pairs). The few Light-only or Dark-only values are listed in section 1.
- Units: the design is CSS px. GPUI px are logical px, so use the numbers as they are.
- Sample content in the artboards (repo names, issues, hostnames, session text) is placeholder data and is not recorded here.
- "read" means the value is drawn in an artboard. "derived" means the design does not draw it and the rule is stated.
- Two artboard families share a pair naming: `<Name>` is Dark, `<Name>Light` is Light.

## 1. Colour tokens

Token names are for this document only (theme keys are in section 7). The semantic layers are chrome (outermost), editor, panel, raised, active.

### 1.1 Surfaces, borders, text

| Token            | Dark      | Light     | Used for                                                                                 | Seen in                                         |
| ---------------- | --------- | --------- | ---------------------------------------------------------------------------------------- | ----------------------------------------------- |
| `bg.chrome`      | `#0D0D0F` | `#EEEEF1` | title bar, tab bar, status bar, rail, text inputs, segmented-control track, query editor | Main, Code, Terminal, Diff, Dialogs, Database   |
| `bg.editor`      | `#111113` | `#FAFAFB` | editor, terminal, main pane, modal footer bar, nested cards                              | Main, Code, Terminal, Diff, Docker, every modal |
| `bg.panel`       | `#171719` | `#F4F4F6` | side panels, menus, popovers, modals, list headers                                       | Main, Menus, Panels, Dialogs, ContextMenus      |
| `bg.raised`      | `#202023` | `#FFFFFF` | row hover, secondary button, active tab, selected row, count pill, kbd                   | Main, Git, Tools, Menus                         |
| `bg.active`      | `#303034` | `#DCDCE1` | secondary button hover, selected segment, selected chip                                  | Container, Docker, Tools, Overlays2             |
| `bg.sunken`      | `#141416` | `#F6F6F8` | list well (GitHub, Database), diff empty-side stripe                                     | GitHub, Database, Diff                          |
| `hairline`       | `#1C1C1F` | `#EDEDF0` | row separators inside lists                                                              | Docker, Container, GitHub, Workspace            |
| `border`         | `#2B2B2F` | `#E3E3E7` | dividers, panel and input borders                                                        | all                                             |
| `border.control` | `#303034` | `#DCDCE1` | button, chip, menu and modal outline, selected-row ring                                  | all                                             |
| `border.hover`   | `#3A3A3F` | `#CDCDD3` | secondary button border on hover                                                         | `.bs:hover` in most artboards                   |
| `border.strong`  | `#45454B` | `#C4C4CB` | primary button border, focused input, active segment, toggle                             | all                                             |
| `text`           | `#E8E8EA` | `#18181B` | primary text, active icons                                                               | all                                             |
| `text.secondary` | `#B8B8BE` | `#46464D` | menu items, terminal body, diff context, secondary labels                                | Menus, Terminal, Diff                           |
| `text.prose`     | `#C9C9CE` | `#2C2C31` | issue table cells, markdown preview body                                                 | Main, Editor                                    |
| `text.muted`     | `#85858C` | `#6B6B73` | captions, section headers, resting icons, placeholder, punctuation                       | all                                             |
| `text.faint`     | `#45454B` | `#C4C4CB` | disabled text, line numbers, path separators, off dots                                   | Code, Diff, Overlays2                           |

### 1.2 Accents and status

| Token                 | Dark      | Light     | Used for                                                      | Seen in                 |
| --------------------- | --------- | --------- | ------------------------------------------------------------- | ----------------------- |
| `accent.link`         | `#8AB4F8` | `#2563C9` | links, type names, README icon, git branch text               | all                     |
| `accent.link.hover`   | `#B3CDFB` | `#1A4FA8` | `a:hover`                                                     | all                     |
| `success`             | `#7FC8A0` | `#1E8450` | added, running dot, up to date, OK usage meter                | Main, Diff, Docker      |
| `error`               | `#E8A0A0` | `#BE3434` | deleted, remove actions, error text                           | Diff, Docker, Overlays2 |
| `warning`             | `#D9B86C` | `#9A6A12` | modified badge, function colour, backtick spans, starting dot | Diff, Code, Panels      |
| `purple`              | `#C79BF2` | `#7E45C9` | keyword, agent badge, `.prettierrc` tint                      | Code, Main              |
| `cyan`                | `#7FB8E8` | `#2A73B5` | blue folder tint (docker, docs, frontend)                     | Main                    |
| `string`              | `#9CCFA8` | `#2A7F4F` | string literals, test icon                                    | Code                    |
| `error.banner.bg`     | `#2A1F1F` | `#FCEDED` | error banner, remove-confirm icon tile                        | Account, Overlays2, Git |
| `error.banner.border` | `#4A3434` | `#EFC4C4` | the same banners                                              | Account, Overlays2, Git |
| `error.banner.link`   | `#F0B4B4` | `#A82020` | link inside an error banner, enabled danger button text       | Account, Overlays2      |
| `danger.btn.bg`       | `#3A2424` | `#FBE4E4` | enabled destructive confirm button                            | Overlays2               |
| `danger.btn.border`   | `#6B3A3A` | `#E0A0A0` | the same button                                               | Overlays2               |
| `warning.chip.border` | `#4A4232` | `#E6D3A3` | "Experimental" tag                                            | Panels                  |

### 1.3 Controls and overlays

| Token                            | Dark                                                       | Light                                                      | Used for                                                       |
| -------------------------------- | ---------------------------------------------------------- | ---------------------------------------------------------- | -------------------------------------------------------------- |
| `button.primary.top` / `.bottom` | `#38383D` / `#2D2D31`                                      | `#FFFFFF` / `#EEEEF1`                                      | primary button gradient, 180deg (top to bottom)                |
| `button.primary.border`          | `#45454B`                                                  | `#C4C4CB`                                                  | primary button border (Main hover raises it to `#55555C` Dark) |
| `button.primary.highlight`       | inset `0 1px 0 rgba(255,255,255,.07)`                      | inset `0 1px 0 rgba(255,255,255,.9)`                       | primary button top edge                                        |
| `highlight.raised`               | inset `0 1px 0 rgba(255,255,255,.05)`                      | inset `0 1px 0 rgba(255,255,255,.9)`                       | active tab, Fetch button                                       |
| `tile.brand` gradient            | `#38383D` to `#202023`                                     | `#FFFFFF` to `#FFFFFF`                                     | About "Z" tile                                                 |
| `toggle.on`                      | track `#45454B`, border `#55555C`, knob `#E8E8EA`          | track `#C4C4CB`, border `#A9A9B1`, knob `#18181B`          | switch on                                                      |
| `toggle.off`                     | track `#202023`, border `#303034`, knob `#85858C`          | track `#FFFFFF`, border `#DCDCE1`, knob `#6B6B73`          | switch off                                                     |
| `focus.ring`                     | `0 0 0 3px rgba(133,133,140,.15)` + border `border.strong` | `0 0 0 3px rgba(107,107,115,.14)` + border `border.strong` | focused input                                                  |
| `status.dot.glow`                | `0 0 0 3px rgba(127,200,160,.12)`                          | `0 0 0 3px rgba(30,132,80,.14)`                            | running/connected dot                                          |
| `shadow.color`                   | `rgba(0,0,0,.55 to .65)`                                   | `rgba(24,24,32,.12 to .15)`                                | all elevation shadows (sizes in 6.5)                           |
| `tile.on.color` text             | `#0D0D0F`                                                  | `#EEEEF1`                                                  | initials on a coloured project tile                            |
| `kbd/count` pill                 | fill `bg.raised`, border `border.control`                  | same tokens                                                | count and shortcut pills                                       |

### 1.4 Folder and file tints (sample from Main and Code)

The design tints icons per name in the Explorer. This is sample data, not a rule: the real set is phase 12. Tint tokens: folder default `text.muted`; yellow `warning` (`backend`); blue `cyan` (`docker`, `docs`, `frontend`); green `success` (`node_modules`, `.nvmrc`); file purple `purple` (`.prettierrc.json`); red `error` (`AGENTS.md`); blue `accent.link` (`README.md`, `.ts`/`.tsx` badges); `string` for test files. Row text: folder names `text`, file names `text.secondary` (Main); selected row `bg.raised` plus 1px `border.control` ring.

### 1.5 Project colour swatches (Workspace artboard)

16 swatches, Dark: `#E8A0A0 #E8B48A #D9B86C #B8C97A #7FC8A0 #6FC2B8 #7FB8E8 #8AB4F8 #A9A2F0 #C79BF2 #E0A0D0 #B8B8BE #85858C #45454B #303034 #E8E8EA`. Light: `#BE3434 #E8B48A #9A6A12 #B8C97A #1E8450 #6FC2B8 #2A73B5 #2563C9 #A9A2F0 #7E45C9 #E0A0D0 #46464D #6B6B73 #C4C4CB #DCDCE1 #18181B`. The hue bar is `linear-gradient(90deg, red, yellow, green, cyan, blue, purple, red)` using the same theme's accents.

### 1.6 Interaction states drawn

| State                              | Rule                                                                                                                 |
| ---------------------------------- | -------------------------------------------------------------------------------------------------------------------- |
| ghost hover (`.row`, `.ib`, `.mi`) | fill `bg.raised`; icon/text to `text`                                                                                |
| secondary button hover (`.bs`)     | fill `bg.active`, border `border.hover`                                                                              |
| primary hover (`.bp`)              | `filter: brightness(1.12)` (Dark Main also border `#55555C`)                                                         |
| tab hover                          | fill `bg.panel`, text `text`                                                                                         |
| link hover                         | `accent.link.hover`                                                                                                  |
| selected row / menu item           | fill `bg.raised` + 1px inset `border.control` ring, text `text`                                                      |
| disabled primary                   | fill `bg.raised`, border `border`, text `text.faint` (Dark) / Light fill `#FFFFFF`, border `#E3E3E7`, text `#C4C4CB` |
| disabled menu item                 | text `text.faint`                                                                                                    |
| transitions                        | `background`/`border-color` `.12s`; swatch scale 1.08 in `.1s`                                                       |

## 2. Syntax colours

Drawn only for TypeScript (Code), SQL (Database), markdown source (Editor) and git output (Sync). Everything else is derived by the family rule in 7.3.

| Role                                   | Dark                                                                                       | Light                                         | Source                                                                       |
| -------------------------------------- | ------------------------------------------------------------------------------------------ | --------------------------------------------- | ---------------------------------------------------------------------------- |
| keyword                                | `#C79BF2`                                                                                  | `#7E45C9`                                     | read: Code `K`                                                               |
| string                                 | `#9CCFA8`                                                                                  | `#2A7F4F`                                     | read: Code `S`                                                               |
| type / class / `new X`                 | `#8AB4F8`                                                                                  | `#2563C9`                                     | read: Code `T`                                                               |
| function / method                      | `#D9B86C`                                                                                  | `#9A6A12`                                     | read: Code `F`                                                               |
| number                                 | `#D9B86C`                                                                                  | `#9A6A12`                                     | read: Database `LIMIT 100`                                                   |
| punctuation / operator                 | `#85858C`                                                                                  | `#6B6B73`                                     | read: Code `P`                                                               |
| plain identifier                       | `#E8E8EA`                                                                                  | `#18181B`                                     | read: Code `X`                                                               |
| comment                                | `#85858C` italic                                                                           | `#6B6B73` italic                              | (derived: design draws no comment; muted, italic to differ from punctuation) |
| line number                            | `#45454B`                                                                                  | `#C4C4CB`                                     | read: Code, Diff                                                             |
| active line number                     | `#E8E8EA`                                                                                  | `#18181B`                                     | read: Code                                                                   |
| active line background                 | `#171719` + 2px left bar `#85858C`                                                         | `#F4F4F6` + 2px left bar `#6B6B73`            | read: Code, Editor, Sync                                                     |
| markdown heading / text / link / fence | `#E8E8EA` / `#B8B8BE` / `#8AB4F8` / `#85858C`                                              | `#18181B` / `#46464D` / `#2563C9` / `#6B6B73` | read: Editor source                                                          |
| markdown inline code (preview)         | fill `bg.raised`, border `border`, radius 5, mono `.88em`                                  | mapped                                        | read: Editor preview                                                         |
| git output                             | muted label `#85858C`, host `#8AB4F8`, hash `#D9B86C`, ref `#E8E8EA`, new/remote `#7FC8A0` | mapped                                        | read: Sync                                                                   |
| logs (Container)                       | time `#45454B`, level `#7FC8A0`, tag `#8AB4F8`, text `#B8B8BE`                             | mapped                                        | read: Container                                                              |
| caret                                  | block 7 x 14, `#85858C`                                                                    | `#6B6B73`                                     | read: Terminal, Diff commit box, Windows                                     |

## 3. Terminal ANSI palette (all derived)

The design draws no ANSI chart. Only these terminal colours are drawn: body `text.secondary`, emphasis `text`, secondary `muted`, prompt user green, path blue, backtick spans yellow, caret `muted`, agent badge purple. The 16-colour set below is **derived** from those accents. Rules: normal = the design accent; `black`/`white` are neutral anchors; **bright** = +10% toward white (Dark) or toward black (Light, so emphasis keeps contrast on a light background), except `black`/`white` which use the overrides noted; **dim** = 60% colour + 40% terminal background (`#111113` Dark, `#FAFAFB` Light), opaque.

| ANSI    | Dark normal | Dark bright | Dark dim  | Light normal | Light bright | Light dim |
| ------- | ----------- | ----------- | --------- | ------------ | ------------ | --------- |
| black   | `#202023`   | `#85858C`   | `#1A1A1D` | `#18181B`    | `#6B6B73`    | `#727275` |
| red     | `#E8A0A0`   | `#EAAAAA`   | `#926768` | `#BE3434`    | `#AB2F2F`    | `#D68384` |
| green   | `#7FC8A0`   | `#8CCEAA`   | `#537F68` | `#1E8450`    | `#1B7748`    | `#76B394` |
| yellow  | `#D9B86C`   | `#DDBF7B`   | `#897548` | `#9A6A12`    | `#8B5F10`    | `#C0A46F` |
| blue    | `#8AB4F8`   | `#96BCF9`   | `#5A739C` | `#2563C9`    | `#2159B5`    | `#7A9FDD` |
| magenta | `#C79BF2`   | `#CDA5F3`   | `#7E6499` | `#7E45C9`    | `#713EB5`    | `#B08DDD` |
| cyan    | `#7FB8E8`   | `#8CBFEA`   | `#537593` | `#2A73B5`    | `#2668A3`    | `#7DA9D1` |
| white   | `#E8E8EA`   | `#FFFFFF`   | `#929294` | `#46464D`    | `#A9A9B1`    | `#8E8E93` |

(derived: `black` Dark = `#202023` and `white` Dark = `#E8E8EA` per the phase brief; Light `black` = `text`, Light `white` = `text.secondary` because the VS Code light convention renders "white" as a readable dark gray; `bright_black` = `muted`; Light `bright_white` = `#A9A9B1`, a value the design already uses for the toggle border.)

Terminal-level keys (read): background `bg.editor`; foreground `text.secondary` `#B8B8BE`/`#46464D`; bright_foreground `text`; dim_foreground `muted`. Caret block 7-8 x 13-15, colour `muted`.

## 4. Diff colours

| Item                                                               | Dark                                                                                      | Light                                                                | Source                                                             |
| ------------------------------------------------------------------ | ----------------------------------------------------------------------------------------- | -------------------------------------------------------------------- | ------------------------------------------------------------------ |
| added row background                                               | `rgba(127,200,160,.09)` = `#7FC8A017`                                                     | `rgba(30,132,80,.09)` = `#1E845017`                                  | read: Diff, DiffLight                                              |
| deleted row background                                             | `rgba(232,160,160,.09)` = `#E8A0A017`                                                     | `rgba(190,52,52,.08)` = `#BE343414`                                  | read                                                               |
| added bar (inset left, 3px, on the added side)                     | `#7FC8A0`                                                                                 | `#1E8450`                                                            | read: `box-shadow: inset 3px 0 0`                                  |
| deleted bar (inset left, 3px, on the deleted side)                 | `#E8A0A0`                                                                                 | `#BE3434`                                                            | read                                                               |
| empty-side stripe                                                  | `repeating-linear-gradient(135deg, #141416 0 6px, #111113 6px 12px)`                      | `repeating-linear-gradient(135deg, #F6F6F8 0 6px, #FAFAFB 6px 12px)` | read                                                               |
| split divider                                                      | 1px `border` between the two panes                                                        | same token                                                           | read                                                               |
| line number: context / added / deleted                             | `#45454B` / `#7FC8A0` / `#E8A0A0`                                                         | `#C4C4CB` / `#1E8450` / `#BE3434`                                    | read                                                               |
| marker column (`+`, `-`), width 14                                 | `#7FC8A0` / `#E8A0A0`                                                                     | `#1E8450` / `#BE3434`                                                | read                                                               |
| code text: context / changed side / opposite side                  | `#B8B8BE` / `#E8E8EA` / `#B8B8BE`                                                         | `#46464D` / `#18181B` / `#46464D`                                    | read                                                               |
| hunk header row                                                    | fill `bg.panel`, 1px `border` top and bottom, 26 high, Inter 11.5 `muted`, glyph for fold | mapped                                                               | read                                                               |
| change counts                                                      | `+N` `success`, `-N` `error`, mono 11.5                                                   | mapped                                                               | read                                                               |
| file status badge (16 x 16, radius 4, 1px border, 10px/700 letter) | `M` `warning`, `U` `success`                                                              | mapped                                                               | read: Diff Source Control list                                     |
| word-level highlight                                               | `#7FC8A038` added, `#E8A0A038` deleted                                                    | `#1E845033` / `#BE343433`                                            | (derived: design draws no word diff; the line colour at about 21%) |

Diff code font: JetBrains Mono 12 / line height 20px (fixed). Gutter: line number column 52 wide, right aligned, padding-right 10.

## 5. Typography

- UI family: **Inter**, fallback `system-ui, sans-serif`. Weights drawn: 400, 500, 600, 700.
- Code and terminal family: **JetBrains Mono**, fallback `monospace`. Weights drawn: 400, 500 (Account, Overlays2 timer), 600 (declared in Main).
- The same pair applies on macOS (no San Francisco/Menlo default). Section 9 lists the font files the repo still lacks.
- Weight use: 400 body and mono code; 500 labels, selected tab, file names in lists, names in rows; 600 headings, primary buttons, uppercase section headers, bold counts; 700 only for project avatar initials, the "Z" mark, and the `PRO` badge.
- Uppercase headers: 11px, weight 600, `letter-spacing: .6px`, `text-transform: uppercase`, colour `text.muted`. Used for panel titles ("Source Control", "Explorer" at 12px in Main), list/table headers, group labels ("Changes", "Tracked").
- Base: body text 13px Inter, `color text`, no explicit line height (normal).

### 5.1 Sizes seen (count over all Dark artboards)

| px                | Count    | Weight    | Where                                                                                        |
| ----------------- | -------- | --------- | -------------------------------------------------------------------------------------------- |
| 9                 | 3        | 400       | tiny play glyph                                                                              |
| 10                | 6        | 700 / 400 | `PRO` badge (700, ls .4px), "Experimental" tag, file-status letter                           |
| 10.5              | 5        | 400       | commit/branch mono chips, count pill, tree type label (mono)                                 |
| 11                | 122      | 400 / 600 | uppercase section headers (600), kbd chips, captions, close glyph, small chips               |
| 11.5              | 31       | 400       | status bar, secondary descriptions, toast sub-text, hunk header, footnotes                   |
| 12                | 155      | 400 / 500 | buttons (compact), captions, terminal text (mono), table cells, diff code (mono), sub-labels |
| 12.5              | 8        | 400 / 500 | Explorer tree row (Code), terminal composer (mono), git output / markdown source (mono)      |
| 13                | 27       | 400 / 600 | base UI, primary button text, code editor (mono)                                             |
| 14                | 8        | 600       | empty-state titles, command input, command search                                            |
| 14.5              | 1        | 400       | markdown preview body                                                                        |
| 15                | 13       | 600       | modal title                                                                                  |
| 16                | 4        | 600       | larger modal title, GitHub page title                                                        |
| 17                | 2        | 600 / 400 | About app name; recovery key (mono, `ls 1px`)                                                |
| 18                | 2        | 600 / 500 | Settings page title (600); pairing code digits (mono 500)                                    |
| 20 / 22 / 24 / 30 | 1-3 each | 600 / 500 | markdown h2 (20), stat value (22 mono), timer (24 mono), markdown h1 (30, ls -.3px)          |

### 5.2 Line heights

| Surface                                 | Size / line height                                                         |
| --------------------------------------- | -------------------------------------------------------------------------- |
| Code editor                             | 13px mono / **1.75**                                                       |
| Markdown source                         | 12.5px mono / 1.85                                                         |
| Git output, command output              | 12.5px mono / 1.75                                                         |
| Diff                                    | 12px mono / **20px**                                                       |
| Terminal (Main)                         | 12px mono / 1.55                                                           |
| Terminal (Terminal, Windows)            | 12px mono / 1.6 (11.5px / 1.6 in the floating window)                      |
| Container logs                          | 12px mono / 1.7                                                            |
| Markdown preview                        | 14.5px / 1.65 (h1 30, h2 20 with 1px `border` underline, padding-bottom 6) |
| two-line list item (name + meta)        | 1.25 to 1.35                                                               |
| multi-line description in a setting row | 1.45 to 1.5                                                                |

### 5.3 Letter spacing

`.6px` uppercase headers (40 uses); `.2px` app name in title bar; `.4px` `PRO` badge; `.5px` and `1px` mono key inputs; `2px` initials input and key chars; `-.3px` markdown h1. Glyph strips drawn with `letter-spacing: 6-8px` are placeholders for icon rows, not a type rule.

## 6. Metrics

### 6.1 Bars and rows

| Element               | Size                                                                                                                                                                                                         |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| title bar             | 40 high, padding 0 12, bottom border `border`, bg chrome; app mark 20 x 20 radius 6 with primary gradient; menu buttons padding 5 x 8 radius 6; search pill 420 x 26 radius 8, fill `bg.panel`               |
| tab bar               | 40 (Main) or 42 (others); tabs aligned bottom with 5px margin in Main                                                                                                                                        |
| tab                   | 30 high, radius 8, padding 0 14 (0 8 0 14 with a close glyph 11px), gap 6 between tabs; active: fill `bg.raised`, 1px `border.control`, inset top highlight, weight 500; inactive: transparent, text `muted` |
| breadcrumb row        | 36 high, padding 0 14, mono 12 `muted`, last segment `text`, separators `faint`                                                                                                                              |
| panel header          | 40 (Main) or 42; padding 0 14-16; bottom border                                                                                                                                                              |
| toolbar (Diff)        | 46 high, fill `bg.panel`                                                                                                                                                                                     |
| file header (Diff)    | 38 high; changed-file row 32 high, radius 8                                                                                                                                                                  |
| info bar under editor | 26 high, 11.5px, `bg.chrome`, top border                                                                                                                                                                     |
| status bar            | 28 high (Main), padding 0 14, gap 18, 11.5px `muted`, top border `border`, bg chrome                                                                                                                         |
| explorer tree row     | **25 high** (Code), radius 6, padding 0 8 0 (8 + 16 x depth), gap 6, 12.5px; Main variant uses padding 5 x 8 (about 28), 13px, 15px icons, gap 10                                                            |
| list row (Docker)     | 32; GitHub issue 36, PR 40; Git commit 30; branch picker item padding 6 x 10 radius 8                                                                                                                        |
| table header          | 32 high, fill `bg.panel`, uppercase 11/600/.6px                                                                                                                                                              |
| Settings nav item     | 28 high, radius 7, indent 10 (30 for children)                                                                                                                                                               |
| worktree card         | radius 10, padding 12 x 14, gap 6                                                                                                                                                                            |
| split-pane handle     | 6 high strip, fill chrome, 1px `border` top and bottom, grip 36 x 2 radius 2 fill `border.control`                                                                                                           |

### 6.2 Buttons

| Kind                   | Height                         | Radius          | Padding     | Style                                                                                                                                                              |
| ---------------------- | ------------------------------ | --------------- | ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| primary (modal)        | 32                             | 8               | 0 14        | gradient 6.5, border `button.primary.border`, weight 600, 13px                                                                                                     |
| primary compact        | 28                             | 7               | 0 10 to 12  | same, 12px                                                                                                                                                         |
| primary large (commit) | 36 or 38                       | 9 to 10         | flex        | wrapped in a 10 radius container with border `border.strong` and shadow `0 1px 2px rgba(0,0,0,.5), 0 6px 16px rgba(0,0,0,.35)` (Dark); split chevron 38 to 40 wide |
| secondary              | 32 (28 in toolbars, 26 inline) | 8 (7, 7)        | 0 14        | fill `bg.raised`, border `border.control`, text `text`, 13/12px                                                                                                    |
| ghost text             | 30                             | 7               | 0 10        | no fill, text `muted`, hover `bg.raised`                                                                                                                           |
| icon button            | 28 x 28 (also 24, 26, 30, 32)  | 7 (6 for 24-26) | -           | transparent, `muted` glyph; emphasised icon button gets `bg.raised` + `border.control`                                                                             |
| segmented control      | 26 to 28 per segment           | 6 (track 9)     | 2-3 x 10-14 | track: padding 3, gap 2, fill `bg.chrome`, 1px `border`; active segment fill `bg.active`, 1px `border.strong`, weight 500; inactive text `muted`                   |
| chip (agent picker)    | 28                             | 8               | 0 12        | 12px; selected looks like an active segment; idle fill `bg.editor`, border `border`, text `text.secondary`                                                         |

### 6.3 Inputs, kbd, badges, dots

| Element               | Size                                                                                                                                                                                                                                                 |
| --------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| text input            | 36 high (38 for recovery key and commit message, 34 inside popovers, 32 search fields), radius 9 (8 for 32), padding 0 12, fill `bg.chrome`, border `border`; focused: border `border.strong` + `focus.ring`; placeholder `muted`                    |
| multi-line commit box | min-height 64, padding 10 12, radius 10                                                                                                                                                                                                              |
| kbd chip              | 11px, 1px `border`, radius 4 to 5, padding 0 5 to 6 (`Ctrl P`, `Esc`)                                                                                                                                                                                |
| count pill            | 11px (10.5 in Diff), radius 10, padding 0 7, fill `bg.raised`, border `border.control` for bordered variant                                                                                                                                          |
| status chip           | 10.5-11px, radius 5-6, padding 1 x 7, 1px border `border.control`, text status colour                                                                                                                                                                |
| toggle                | 38 x 22, radius 11, knob 16 (left 2 off, 18 on), knob shadow `0 1px 3px rgba(0,0,0,.5)`; small variant 30 x 18, knob 12                                                                                                                              |
| status dot            | 7 circle (6 small, 8 in graph), running dot has the glow in 1.3                                                                                                                                                                                      |
| progress bar          | status bar 28 x 4 radius 2; usage popover 5 radius 3; stat card 6 radius 3; footprint 4 radius 2 x 90 wide; track `bg.raised` or `border`                                                                                                            |
| avatars and tiles     | 18 circle (commit author); 28 radius 8 (device row); 30 radius 8 (account); 34 radius 9 (modal icon tile); 36 radius 10 (project tile, reminder icon); 44 radius 12 (preview, empty state); 52 radius 14 (empty-state hero); About mark 56 radius 14 |
| empty-state tile      | 44 or 52, radius 12-14, fill `bg.panel`, 1px `border`, 20-24px icon stroke 1.6 `muted`                                                                                                                                                               |

### 6.4 Menus, popovers, modals

| Element            | Size                                                                                                                                                                                                                                                                                                                                                              |
| ------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| menu / popover     | radius 12, padding 6, fill `bg.panel`, 1px `border.control` (some `border`), shadow `0 20px 50px rgba(0,0,0,.55 to .6)`; width 220 to 300 (Account 260, context menus 270-280, sync 290, remote 300, floating launcher 240, usage 330, footprint 440)                                                                                                             |
| menu item          | height 27 (context menus), 28 (checkable menus), 29 (launcher, sync), 30 (Account, New menu), 32 (command palette, radius 8), 34 (New session); radius 7; padding 0 10; text `text.secondary`, hover and selected `text` on `bg.raised`; shortcut mono 11 `muted`, right aligned; checkmark column 14 in `success`                                                |
| menu separator     | 1px `border`, margin 5 4                                                                                                                                                                                                                                                                                                                                          |
| menu section label | 11/600 uppercase, padding 6 10 4, `muted`                                                                                                                                                                                                                                                                                                                         |
| command palette    | 520 wide, radius 14, input row 48, shortcut footer                                                                                                                                                                                                                                                                                                                |
| quick open         | 500 wide, radius 12, input row 44, footer bar `bg.editor`                                                                                                                                                                                                                                                                                                         |
| modal              | radius 14, 1px `border.control`, shadow `0 24px 60px rgba(0,0,0,.6)`; widths 420 (About), 460 (confirm), 500 to 600 (forms), settings 944 x 716; header padding 16-18, title 15-16/600, subtitle 12 `muted`; body padding 10 18; **footer bar** padding 12 x 18, fill `bg.editor`, top 1px `border`, buttons right aligned gap 8; footer left holds ghost actions |
| toast              | radius 12, padding 10 10 10 12, fill `bg.raised`, 1px `border.control`, shadow `0 16px 40px rgba(0,0,0,.6)`, status tile 22 radius 6                                                                                                                                                                                                                              |
| tooltip            | radius 9, padding 8 x 10, fill `bg.raised`, 1px `border.control`, shadow `0 12px 30px rgba(0,0,0,.55)`, title 13/500 + mono 11 `muted` meta                                                                                                                                                                                                                       |
| settings row       | card radius 12, 1px `border`, fill `bg.editor`; row padding 14 x 16, gap 24; select min-width 130 x 32 radius 8; stepper 32 high                                                                                                                                                                                                                                  |
| floating window    | radius 12, title strip 36 with three 11 px dots `border.strong`, 1px `border.control`, shadow `0 24px 60px`                                                                                                                                                                                                                                                       |

### 6.5 Radii, shadows, gradients

- Radii used (count): 8 (85), 7 (85), 6 (46), 10 (41), 12 (39), 9 (28), 5 (18), 14 (18), 4 (10), 3 (5), 2 (3), 16 (1: Reminders card), 11 (toggle), 1 (caret).
- Shadows Dark: modal `0 24px 60px rgba(0,0,0,.6)` (17 uses); popover `0 20px 50px rgba(0,0,0,.55-.6)`; toast `0 16px 40px rgba(0,0,0,.6)`; tooltip `0 12px 30px rgba(0,0,0,.55)`; primary button `inset 0 1px 0 rgba(255,255,255,.07)` (+ `0 4px 12px rgba(0,0,0,.35)` on empty-state CTA); focus ring `0 0 0 3px rgba(133,133,140,.15)`; selected ring `inset 0 0 0 1px #303034`.
- Shadows Light: the same offsets with `rgba(24,24,32,.12 to .15)`; button highlight `inset 0 1px 0 rgba(255,255,255,.9)`; focus ring `rgba(107,107,115,.14)`; selected ring `inset 0 0 0 1px #DCDCE1`.
- Gradients: primary button 180deg `#38383D` to `#2D2D31` (Dark), `#FFFFFF` to `#EEEEF1` (Light); About tile `#38383D` to `#202023` (Dark), flat `#FFFFFF` (Light); selected project tile uses the primary gradient plus `border.strong`.

### 6.6 Rail (layout kept, style changes)

| Element                             | Size and style                                                                                                                                                                                                                                                     |
| ----------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| rail                                | 56 wide, fill `bg.chrome`, right border `border`, padding 10 x 0, gap 8, items centred                                                                                                                                                                             |
| project tile                        | 36 x 36, radius 10, 12px/600 initials (700 in the Workspace artboard); selected: primary gradient, border `border.strong`, text `text`, inset highlight; unselected: fill `bg.panel`, 1px `border`, text `muted`                                                   |
| separator                           | 24 x 1, `border`, margin 6 x 0                                                                                                                                                                                                                                     |
| rail button                         | 38 x 38, radius 10, icon 18 stroke 1.7 round caps; resting: transparent, 1px transparent border, icon `muted`; active: fill `bg.raised`, border `border.control`, icon `text`                                                                                      |
| active indicator                    | 3 x 16, radius 0 3 3 0, left -10, top 10, colour `muted` for panel buttons (Main); 3 x 18 at top 9 in `text` colour for the project tile (Workspace)                                                                                                               |
| project rail card (standalone mock) | 56 wide, radius 12, 1px `border`, fill `bg.editor`                                                                                                                                                                                                                 |
| ordering                            | Main draws: project tiles, separator, then Branches, Source control, Pull requests, Browser, Database, Docker, Notes, Claude, Models, Agents, Settings, Account. This ordering is the artboard sample; the real rail order and items stay as they are in `sidebar` |

### 6.7 Window frame sizes (Main, 1920 x 1080)

Left Source Control panel 430, right Explorer 440 (Code 380, Diff 420), Database tree 330, Settings nav 230, Usage popover 330. Treat these as default dock sizes only where the dock has no stored size.

## 7. Theme-key mapping (`assets/themes/vscode-2026/vscode-2026.json`)

Source counts (verified by script): the file has 2 themes, each with **150 keys under `style`**. Three of those are objects (`players`, `syntax`, `accents`), so there are **147 flat colour keys**, **45 syntax keys** (the phase brief said 44) and 8 players + 6 accents. The Dark and Light themes have identical key sets. `Dark 2026` becomes `Zode Dark`, `Light 2026` becomes `Zode Light` (phase 02). Alpha is written `#RRGGBBAA` as in the current file.

Legend in the note column: **read** = the value appears in an artboard (named); **derived** = built from the tokens in sections 1-6, with the rule.

### 7.1 Tokens with no theme key today (decision for phases 02 and 06)

The theme JSON can only carry the keys in 7.2 to 7.5. The design uses several more values that no key can hold. Phases 02 and 06 must decide where they live. Suggested rule: one small per-appearance palette next to `theme::BrandColors` (`crates/theme/src/brand.rs`), read through helper functions in `crates/ui/src/styles/brand.rs`, so no schema, importer or extension-facing surface changes (the app will have two fixed themes and no theme extensions). The values:

| Token                                                       | Dark                                                        | Light                                                      | Used by                                                                                                                                                                                                             |
| ----------------------------------------------------------- | ----------------------------------------------------------- | ---------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `text.secondary`                                            | `#B8B8BE`                                                   | `#46464D`                                                  | idle menu items, diff context text, markdown source body, secondary labels                                                                                                                                          |
| `text.prose`                                                | `#C9C9CE`                                                   | `#2C2C31`                                                  | issue-table cells, markdown preview body                                                                                                                                                                            |
| `border.hover`                                              | `#3A3A3F`                                                   | `#CDCDD3`                                                  | secondary button hover border                                                                                                                                                                                       |
| `button.primary` gradient top / bottom / border / highlight | `#38383D` / `#2D2D31` / `#45454B` / `rgba(255,255,255,.07)` | `#FFFFFF` / `#EEEEF1` / `#C4C4CB` / `rgba(255,255,255,.9)` | every primary button, selected project tile, About tile                                                                                                                                                             |
| `button.primary` hover: gradient bottom / border            | `#323237` / `#55555C`                                       | `#E6E6EA` / `#C4C4CB`                                      | primary button under the pointer. Dark is the gradient times 1.12 (`brightness(1.12)`) and the border Main draws; Light is derived (brightening white cannot be seen, so both stops step down and the border stays) |
| `highlight.raised`                                          | `rgba(255,255,255,.05)`                                     | `rgba(255,255,255,.9)`                                     | the one-pixel line along the top edge of the active tab (section 1.3)                                                                                                                                               |
| `focus.ring` (3px ring)                                     | `rgba(133,133,140,.15)`                                     | `rgba(107,107,115,.14)`                                    | focused inputs (border itself uses `border.focused`)                                                                                                                                                                |
| `toggle.on` border / `toggle.on` knob                       | `#55555C` / `#E8E8EA`                                       | `#A9A9B1` / `#18181B`                                      | switch on state (track is `border.strong`: `#45454B` / `#C4C4CB`)                                                                                                                                                   |
| `danger.btn` bg / border / text                             | `#3A2424` / `#6B3A3A` / `#F0B4B4`                           | `#FBE4E4` / `#E0A0A0` / `#A82020`                          | enabled destructive confirm                                                                                                                                                                                         |
| `error.banner.link`                                         | `#F0B4B4`                                                   | `#A82020`                                                  | link inside error banner                                                                                                                                                                                            |
| `warning.chip.border`                                       | `#4A4232`                                                   | `#E6D3A3`                                                  | "Experimental" tag                                                                                                                                                                                                  |
| `status.dot.glow`                                           | `rgba(127,200,160,.12)`                                     | `rgba(30,132,80,.14)`                                      | running/connected dot                                                                                                                                                                                               |
| `tile.on.color` text                                        | `#0D0D0F`                                                   | `#EEEEF1`                                                  | initials on a coloured project tile                                                                                                                                                                                 |
| `shadow.color` (opaque base)                                | `#000000`                                                   | `#181820`                                                  | every elevation shadow; the alpha per overlay is in 6.5 (Dark .55-.6, Light .12-.15)                                                                                                                                |
| `bg.sunken`                                                 | `#141416`                                                   | `#F6F6F8`                                                  | the GitHub list well and the empty side of a split diff (stripe bands of 6 px over the editor fill). Surfaced as `BrandColors::sunken` / `ui::brand_sunken`                                                         |

Where a component needs one of these and no helper exists yet, add it to that palette. Do not borrow a nearby theme key: it shifts contrast by one step and breaks the pixel match.

### 7.2 Flat colour keys (147)

| Key                                            | Dark        | Light       | Note                                                                                   |
| ---------------------------------------------- | ----------- | ----------- | -------------------------------------------------------------------------------------- |
| `border`                                       | `#2B2B2F`   | `#E3E3E7`   | read: dividers and panel borders on every artboard                                     |
| `border.variant`                               | `#1C1C1F`   | `#EDEDF0`   | read: row separators in Docker, Container, GitHub, Database lists                      |
| `border.focused`                               | `#45454B`   | `#C4C4CB`   | read: focused input border (Dialogs, Tools); the 3px ring is `input.focus_ring` below  |
| `border.selected`                              | `#303034`   | `#DCDCE1`   | read: 1px inset ring on selected rows (Menus, Git, Panels)                             |
| `border.transparent`                           | `#00000000` | `#00000000` | transparent                                                                            |
| `border.disabled`                              | `#2B2B2F`   | `#E3E3E7`   | read: disabled button border (Overlays2, Account)                                      |
| `elevated_surface.background`                  | `#171719`   | `#F4F4F6`   | read: menus, popovers, modals all use the panel colour with a `border.control` outline |
| `surface.background`                           | `#171719`   | `#F4F4F6`   | read: side panels (Source Control, Explorer, Sessions)                                 |
| `background`                                   | `#0D0D0F`   | `#EEEEF1`   | read: window root behind panes (Main `#0D0D0F`)                                        |
| `element.background`                           | `#202023`   | `#FFFFFF`   | read: secondary button fill                                                            |
| `element.hover`                                | `#303034`   | `#DCDCE1`   | read: `.bs:hover` fill                                                                 |
| `element.active`                               | `#3A3A3F`   | `#CDCDD3`   | derived: pressed = the `.bs:hover` border step (no pressed state is drawn)             |
| `element.selected`                             | `#303034`   | `#DCDCE1`   | read: selected segment / chip fill                                                     |
| `element.disabled`                             | `#202023`   | `#FFFFFF`   | read: disabled primary fill (Overlays2, Dialogs2)                                      |
| `drop_target.background`                       | `#8AB4F81F` | `#2563C91F` | derived: link at 12%                                                                   |
| `ghost_element.background`                     | `#00000000` | `#00000000` | transparent                                                                            |
| `ghost_element.hover`                          | `#202023`   | `#FFFFFF`   | read: `.row:hover`, `.ib:hover`, `.mi:hover`                                           |
| `ghost_element.active`                         | `#303034`   | `#DCDCE1`   | derived: pressed ghost = hover step up (`active`)                                      |
| `ghost_element.selected`                       | `#202023`   | `#FFFFFF`   | read: selected rail button / tree row fill                                             |
| `ghost_element.disabled`                       | `#00000000` | `#00000000` | transparent                                                                            |
| `text`                                         | `#E8E8EA`   | `#18181B`   | read: primary text. `text.secondary` `#B8B8BE`/`#46464D` has no key, see section 7.1   |
| `text.muted`                                   | `#85858C`   | `#6B6B73`   | read: labels, captions, resting glyphs                                                 |
| `text.placeholder`                             | `#85858C`   | `#6B6B73`   | read: `input::placeholder`                                                             |
| `text.disabled`                                | `#45454B`   | `#C4C4CB`   | read: disabled item text (Paste, disabled buttons)                                     |
| `text.accent`                                  | `#8AB4F8`   | `#2563C9`   | read: links and accent text                                                            |
| `icon`                                         | `#85858C`   | `#6B6B73`   | read: resting icon colour (rail, toolbar buttons)                                      |
| `icon.muted`                                   | `#85858C`   | `#6B6B73`   | derived: design has one resting icon colour                                            |
| `icon.disabled`                                | `#45454B`   | `#C4C4CB`   | read: Forward arrow disabled (Windows)                                                 |
| `icon.placeholder`                             | `#85858C`   | `#6B6B73`   | derived: same as `text.placeholder`                                                    |
| `icon.accent`                                  | `#8AB4F8`   | `#2563C9`   | derived: same as `text.accent`                                                         |
| `status_bar.background`                        | `#0D0D0F`   | `#EEEEF1`   | read: status bar                                                                       |
| `title_bar.background`                         | `#0D0D0F`   | `#EEEEF1`   | read: title bar                                                                        |
| `title_bar.inactive_background`                | `#0D0D0F`   | `#EEEEF1`   | derived: design draws no inactive window; keep identical                               |
| `toolbar.background`                           | `#111113`   | `#FAFAFB`   | read: breadcrumb row has no own fill (Code, Editor)                                    |
| `tab_bar.background`                           | `#0D0D0F`   | `#EEEEF1`   | read: tab bar                                                                          |
| `tab.inactive_background`                      | `#0D0D0F`   | `#EEEEF1`   | read: inactive tab has no fill; hover is `panel` (`.tab:hover`)                        |
| `tab.active_background`                        | `#202023`   | `#FFFFFF`   | read: active tab fill, plus 1px `border.control` and inset top highlight               |
| `search.match_background`                      | `#D9B86C40` | `#9A6A1240` | derived: warning at 25% (design draws no match highlight)                              |
| `search.active_match_background`               | `#D9B86C73` | `#9A6A1273` | derived: warning at 45%                                                                |
| `panel.background`                             | `#171719`   | `#F4F4F6`   | read: dock panels                                                                      |
| `panel.focused_border`                         | `#45454B`   | `#C4C4CB`   | derived: design draws no focused-panel ring; neutral strong border                     |
| `pane.focused_border`                          | `#45454B`   | `#C4C4CB`   | derived: as `panel.focused_border`                                                     |
| `scrollbar.thumb.background`                   | `#85858C66` | `#6B6B7366` | derived: muted at 40% (no scrollbar drawn)                                             |
| `scrollbar.thumb.hover_background`             | `#85858C80` | `#6B6B7380` | derived: muted at 50%                                                                  |
| `scrollbar.thumb.border`                       | `#00000000` | `#00000000` | derived: no thumb outline in the design language                                       |
| `scrollbar.track.background`                   | `#00000000` | `#00000000` | derived: transparent track (content shows through)                                     |
| `scrollbar.track.border`                       | `#00000000` | `#00000000` | derived: no track outline                                                              |
| `editor.foreground`                            | `#E8E8EA`   | `#18181B`   | read: plain identifiers in Code (`X`)                                                  |
| `editor.background`                            | `#111113`   | `#FAFAFB`   | read: Code, Editor, Diff, Terminal body                                                |
| `editor.gutter.background`                     | `#111113`   | `#FAFAFB`   | read: gutter has no own fill                                                           |
| `editor.subheader.background`                  | `#171719`   | `#F4F4F6`   | read: diff hunk/fold header row (`#171719`)                                            |
| `editor.active_line.background`                | `#171719`   | `#F4F4F6`   | read: Code active line (+ 2px left bar `muted`)                                        |
| `editor.highlighted_line.background`           | `#171719`   | `#F4F4F6`   | derived: same as active line (current theme also equal)                                |
| `editor.line_number`                           | `#45454B`   | `#C4C4CB`   | read: Code/Diff/Sync gutter numbers                                                    |
| `editor.active_line_number`                    | `#E8E8EA`   | `#18181B`   | read: Code active line number                                                          |
| `editor.hover_line_number`                     | `#B8B8BE`   | `#46464D`   | derived: between resting and active                                                    |
| `editor.invisible`                             | `#45454B99` | `#C4C4CB99` | derived: faint at 60% (none drawn)                                                     |
| `editor.wrap_guide`                            | `#2B2B2F`   | `#E3E3E7`   | derived: border colour (none drawn)                                                    |
| `editor.active_wrap_guide`                     | `#45454B`   | `#C4C4CB`   | derived: strong border                                                                 |
| `editor.document_highlight.read_background`    | `#8AB4F824` | `#2563C924` | derived: link at 14%                                                                   |
| `editor.document_highlight.write_background`   | `#8AB4F83D` | `#2563C93D` | derived: link at 24%                                                                   |
| `editor.document_highlight.bracket_background` | `#8AB4F833` | `#2563C933` | derived: link at 20%                                                                   |
| `terminal.background`                          | `#111113`   | `#FAFAFB`   | read: Terminal / Main terminal body                                                    |
| `terminal.foreground`                          | `#B8B8BE`   | `#46464D`   | read: terminal body text `#B8B8BE`                                                     |
| `terminal.bright_foreground`                   | `#E8E8EA`   | `#18181B`   | read: emphasised terminal text `#E8E8EA`                                               |
| `terminal.dim_foreground`                      | `#85858C`   | `#6B6B73`   | read: terminal secondary text `#85858C`                                                |
| `terminal.ansi.black`                          | `#202023`   | `#18181B`   | derived: neutral anchor (section 3)                                                    |
| `terminal.ansi.bright_black`                   | `#85858C`   | `#6B6B73`   | derived: override                                                                      |
| `terminal.ansi.dim_black`                      | `#1A1A1D`   | `#727275`   | derived: 60% colour + 40% terminal background                                          |
| `terminal.ansi.red`                            | `#E8A0A0`   | `#BE3434`   | derived: accent of the design (section 3)                                              |
| `terminal.ansi.bright_red`                     | `#EAAAAA`   | `#AB2F2F`   | derived: +10% toward white (Dark) / toward black (Light)                               |
| `terminal.ansi.dim_red`                        | `#926768`   | `#D68384`   | derived: 60% colour + 40% terminal background                                          |
| `terminal.ansi.green`                          | `#7FC8A0`   | `#1E8450`   | derived: accent of the design (section 3)                                              |
| `terminal.ansi.bright_green`                   | `#8CCEAA`   | `#1B7748`   | derived: +10% toward white (Dark) / toward black (Light)                               |
| `terminal.ansi.dim_green`                      | `#537F68`   | `#76B394`   | derived: 60% colour + 40% terminal background                                          |
| `terminal.ansi.yellow`                         | `#D9B86C`   | `#9A6A12`   | derived: accent of the design (section 3)                                              |
| `terminal.ansi.bright_yellow`                  | `#DDBF7B`   | `#8B5F10`   | derived: +10% toward white (Dark) / toward black (Light)                               |
| `terminal.ansi.dim_yellow`                     | `#897548`   | `#C0A46F`   | derived: 60% colour + 40% terminal background                                          |
| `terminal.ansi.blue`                           | `#8AB4F8`   | `#2563C9`   | derived: accent of the design (section 3)                                              |
| `terminal.ansi.bright_blue`                    | `#96BCF9`   | `#2159B5`   | derived: +10% toward white (Dark) / toward black (Light)                               |
| `terminal.ansi.dim_blue`                       | `#5A739C`   | `#7A9FDD`   | derived: 60% colour + 40% terminal background                                          |
| `terminal.ansi.magenta`                        | `#C79BF2`   | `#7E45C9`   | derived: accent of the design (section 3)                                              |
| `terminal.ansi.bright_magenta`                 | `#CDA5F3`   | `#713EB5`   | derived: +10% toward white (Dark) / toward black (Light)                               |
| `terminal.ansi.dim_magenta`                    | `#7E6499`   | `#B08DDD`   | derived: 60% colour + 40% terminal background                                          |
| `terminal.ansi.cyan`                           | `#7FB8E8`   | `#2A73B5`   | derived: accent of the design (section 3)                                              |
| `terminal.ansi.bright_cyan`                    | `#8CBFEA`   | `#2668A3`   | derived: +10% toward white (Dark) / toward black (Light)                               |
| `terminal.ansi.dim_cyan`                       | `#537593`   | `#7DA9D1`   | derived: 60% colour + 40% terminal background                                          |
| `terminal.ansi.white`                          | `#E8E8EA`   | `#46464D`   | derived: neutral anchor (section 3)                                                    |
| `terminal.ansi.bright_white`                   | `#FFFFFF`   | `#A9A9B1`   | derived: override                                                                      |
| `terminal.ansi.dim_white`                      | `#929294`   | `#8E8E93`   | derived: 60% colour + 40% terminal background                                          |
| `link_text.hover`                              | `#B3CDFB`   | `#1A4FA8`   | read: `a:hover`                                                                        |
| `version_control.added`                        | `#7FC8A0`   | `#1E8450`   | read: Diff +N counts, U badge                                                          |
| `version_control.modified`                     | `#D9B86C`   | `#9A6A12`   | read: Diff M badge, Modified chip                                                      |
| `version_control.word_added`                   | `#7FC8A038` | `#1E845033` | derived: added colour at 22% (no word diff drawn)                                      |
| `version_control.word_deleted`                 | `#E8A0A038` | `#BE343433` | derived: deleted colour at 22%                                                         |
| `version_control.deleted`                      | `#E8A0A0`   | `#BE3434`   | read: Diff -N counts and deleted bar                                                   |
| `version_control.conflict_marker.ours`         | `#7FC8A026` | `#1E845026` | derived: success at 15%                                                                |
| `version_control.conflict_marker.theirs`       | `#E8A0A026` | `#BE343426` | derived: error at 15%                                                                  |
| `conflict`                                     | `#E8A0A0`   | `#BE3434`   | derived: conflict reads as an error                                                    |
| `conflict.background`                          | `#E8A0A01A` | `#BE34341A` | derived: error at 10% (same alpha as current theme)                                    |
| `conflict.border`                              | `#E8A0A066` | `#BE343466` | derived: error at 40%                                                                  |
| `created`                                      | `#7FC8A0`   | `#1E8450`   | read: added                                                                            |
| `created.background`                           | `#7FC8A017` | `#1E845017` | read: Diff added row background (Dark .09, Light .09)                                  |
| `created.border`                               | `#7FC8A066` | `#1E845066` | derived: success at 40%                                                                |
| `deleted`                                      | `#E8A0A0`   | `#BE3434`   | read: deleted                                                                          |
| `deleted.background`                           | `#E8A0A017` | `#BE343414` | read: Diff deleted row background (Dark .09, Light .08)                                |
| `deleted.border`                               | `#E8A0A066` | `#BE343466` | derived: error at 40%                                                                  |
| `error`                                        | `#E8A0A0`   | `#BE3434`   | read: error text/icons                                                                 |
| `error.background`                             | `#2A1F1F`   | `#FCEDED`   | read: error banner (Account, Overlays2)                                                |
| `error.border`                                 | `#4A3434`   | `#EFC4C4`   | read: error banner border                                                              |
| `hidden`                                       | `#85858C`   | `#6B6B73`   | derived: dimmed items use `muted`                                                      |
| `hidden.background`                            | `#85858C1A` | `#6B6B731A` | derived: hidden colour at 10% (alpha as current theme)                                 |
| `hidden.border`                                | `#85858C66` | `#6B6B7366` | derived: hidden colour at 40% (alpha as current theme)                                 |
| `hint`                                         | `#85858C`   | `#6B6B73`   | derived: hints use `muted`                                                             |
| `hint.background`                              | `#85858C1A` | `#6B6B731A` | derived: hint colour at 10% (alpha as current theme)                                   |
| `hint.border`                                  | `#85858C66` | `#6B6B7366` | derived: hint colour at 40% (alpha as current theme)                                   |
| `ignored`                                      | `#85858C`   | `#6B6B73`   | derived: ignored files use `muted`                                                     |
| `ignored.background`                           | `#85858C1A` | `#6B6B731A` | derived: ignored colour at 10% (alpha as current theme)                                |
| `ignored.border`                               | `#85858C66` | `#6B6B7366` | derived: ignored colour at 40% (alpha as current theme)                                |
| `info`                                         | `#8AB4F8`   | `#2563C9`   | derived: info uses link blue                                                           |
| `info.background`                              | `#8AB4F81A` | `#2563C91A` | derived: info colour at 10% (alpha as current theme)                                   |
| `info.border`                                  | `#8AB4F866` | `#2563C966` | derived: info colour at 40% (alpha as current theme)                                   |
| `modified`                                     | `#D9B86C`   | `#9A6A12`   | read: Modified chip                                                                    |
| `modified.background`                          | `#D9B86C1A` | `#9A6A121A` | derived: modified colour at 10% (alpha as current theme)                               |
| `modified.border`                              | `#D9B86C66` | `#9A6A1266` | derived: modified colour at 40% (alpha as current theme)                               |
| `predictive`                                   | `#45454B`   | `#C4C4CB`   | derived: ghost text uses `faint`                                                       |
| `predictive.background`                        | `#45454B1A` | `#C4C4CB1A` | derived: predictive colour at 10% (alpha as current theme)                             |
| `predictive.border`                            | `#45454B66` | `#C4C4CB66` | derived: predictive colour at 40% (alpha as current theme)                             |
| `renamed`                                      | `#8AB4F8`   | `#2563C9`   | derived: renamed uses link blue                                                        |
| `renamed.background`                           | `#8AB4F81A` | `#2563C91A` | derived: renamed colour at 10% (alpha as current theme)                                |
| `renamed.border`                               | `#8AB4F866` | `#2563C966` | derived: renamed colour at 40% (alpha as current theme)                                |
| `success`                                      | `#7FC8A0`   | `#1E8450`   | read: success                                                                          |
| `success.background`                           | `#7FC8A01A` | `#1E84501A` | derived: success colour at 10% (alpha as current theme)                                |
| `success.border`                               | `#7FC8A066` | `#1E845066` | derived: success colour at 40% (alpha as current theme)                                |
| `unreachable`                                  | `#45454B`   | `#C4C4CB`   | derived: faint                                                                         |
| `unreachable.background`                       | `#45454B1A` | `#C4C4CB1A` | derived: unreachable colour at 10% (alpha as current theme)                            |
| `unreachable.border`                           | `#45454B66` | `#C4C4CB66` | derived: unreachable colour at 40% (alpha as current theme)                            |
| `warning`                                      | `#D9B86C`   | `#9A6A12`   | read: warning                                                                          |
| `warning.background`                           | `#D9B86C1A` | `#9A6A121A` | derived: warning colour at 10% (alpha as current theme)                                |
| `warning.border`                               | `#D9B86C66` | `#9A6A1266` | derived: warning colour at 40% (alpha as current theme)                                |
| `background.appearance`                        | `opaque`    | `opaque`    | unchanged                                                                              |
| `pane_group.border`                            | `#2B2B2F`   | `#E3E3E7`   | read: split handle strip border (Terminal)                                             |
| `scrollbar.thumb.active_background`            | `#85858C99` | `#6B6B7399` | derived: muted at 60%                                                                  |
| `minimap.thumb.background`                     | `#85858C66` | `#6B6B7366` | derived: as scrollbar thumb                                                            |
| `minimap.thumb.hover_background`               | `#85858C80` | `#6B6B7380` | derived: as scrollbar thumb hover                                                      |
| `minimap.thumb.active_background`              | `#85858C99` | `#6B6B7399` | derived: as scrollbar thumb active                                                     |
| `vim.yank.background`                          | `#303034`   | `#DCDCE1`   | derived: visible flash = `active`                                                      |

### 7.3 Syntax keys (45)

Family rule for languages the design does not draw: **keyword family** (purple) keyword, tag, preproc, special punctuation; **string family** (green) string; **type family** (blue) type, enum, variant, namespace, attribute, constructor; **function family** (yellow) function, number, boolean, selector, escape, list marker; **cyan** constant, regex, special strings, special variables; **plain** (`text`) variable, property, label, embedded, primary; **muted** punctuation, operator, comment, hint; **faint** predictive. Italic and weight come from the current file unless noted.

| Key                       | Dark      | Light     | Style      | Note                                                                           |
| ------------------------- | --------- | --------- | ---------- | ------------------------------------------------------------------------------ |
| `attribute`               | `#8AB4F8` | `#2563C9` | -          | derived: type family                                                           |
| `boolean`                 | `#D9B86C` | `#9A6A12` | -          | derived: same family as number                                                 |
| `comment`                 | `#85858C` | `#6B6B73` | italic     | derived: design draws no comment; muted, italic so it differs from punctuation |
| `comment.doc`             | `#85858C` | `#6B6B73` | italic     | derived: as comment                                                            |
| `constant`                | `#7FB8E8` | `#2A73B5` | -          | derived: cyan accent for named constants                                       |
| `constructor`             | `#8AB4F8` | `#2563C9` | -          | read: Code (`new Set` class name uses the type colour)                         |
| `embedded`                | `#E8E8EA` | `#18181B` | -          | derived: plain text                                                            |
| `emphasis`                | `#E8E8EA` | `#18181B` | italic     | derived: plain text, italic                                                    |
| `emphasis.strong`         | `#E8E8EA` | `#18181B` | weight 700 | derived: plain text, weight 700                                                |
| `function`                | `#D9B86C` | `#9A6A12` | -          | read: Code `F`                                                                 |
| `keyword`                 | `#C79BF2` | `#7E45C9` | -          | read: Code `K`                                                                 |
| `label`                   | `#E8E8EA` | `#18181B` | -          | derived: plain text                                                            |
| `link_text`               | `#8AB4F8` | `#2563C9` | -          | read: Editor markdown source links                                             |
| `link_uri`                | `#8AB4F8` | `#2563C9` | -          | read: Editor markdown source links                                             |
| `number`                  | `#D9B86C` | `#9A6A12` | -          | read: Database SQL `LIMIT 100`                                                 |
| `operator`                | `#85858C` | `#6B6B73` | -          | derived: operators drawn like punctuation (`=>`, `<` in Code)                  |
| `preproc`                 | `#C79BF2` | `#7E45C9` | -          | derived: keyword family                                                        |
| `property`                | `#E8E8EA` | `#18181B` | -          | derived: plain text                                                            |
| `punctuation`             | `#85858C` | `#6B6B73` | -          | read: Code `P`                                                                 |
| `punctuation.bracket`     | `#85858C` | `#6B6B73` | -          | read: Code `P`                                                                 |
| `punctuation.delimiter`   | `#85858C` | `#6B6B73` | -          | read: Code `P`                                                                 |
| `punctuation.list_marker` | `#D9B86C` | `#9A6A12` | -          | derived: warning accent marks list bullets                                     |
| `punctuation.special`     | `#C79BF2` | `#7E45C9` | -          | derived: keyword family                                                        |
| `string`                  | `#9CCFA8` | `#2A7F4F` | -          | read: Code `S`                                                                 |
| `string.escape`           | `#D9B86C` | `#9A6A12` | -          | derived: escapes stand out from the string colour                              |
| `string.regex`            | `#7FB8E8` | `#2A73B5` | -          | derived: cyan so regex differs from plain strings                              |
| `string.special`          | `#7FB8E8` | `#2A73B5` | -          | derived: cyan                                                                  |
| `string.special.symbol`   | `#7FB8E8` | `#2A73B5` | -          | derived: cyan                                                                  |
| `tag`                     | `#C79BF2` | `#7E45C9` | -          | derived: keyword family                                                        |
| `text.literal`            | `#D9B86C` | `#9A6A12` | -          | derived: inline code uses warning accent                                       |
| `title`                   | `#E8E8EA` | `#18181B` | weight 700 | read: Editor markdown headings `H`; weight kept                                |
| `type`                    | `#8AB4F8` | `#2563C9` | -          | read: Code `T`                                                                 |
| `variable`                | `#E8E8EA` | `#18181B` | -          | read: Code plain identifiers `X`                                               |
| `variable.special`        | `#7FB8E8` | `#2A73B5` | -          | derived: cyan                                                                  |
| `enum`                    | `#8AB4F8` | `#2563C9` | -          | derived: type family                                                           |
| `namespace`               | `#8AB4F8` | `#2563C9` | -          | derived: type family                                                           |
| `selector`                | `#D9B86C` | `#9A6A12` | -          | derived: function family                                                       |
| `selector.pseudo`         | `#D9B86C` | `#9A6A12` | -          | derived: function family                                                       |
| `punctuation.markup`      | `#85858C` | `#6B6B73` | -          | derived: punctuation                                                           |
| `diff.plus`               | `#7FC8A0` | `#1E8450` | -          | read: Diff                                                                     |
| `diff.minus`              | `#E8A0A0` | `#BE3434` | -          | read: Diff                                                                     |
| `primary`                 | `#E8E8EA` | `#18181B` | -          | read: editor foreground                                                        |
| `variant`                 | `#8AB4F8` | `#2563C9` | -          | derived: type family                                                           |
| `hint`                    | `#85858C` | `#6B6B73` | -          | derived: inlay hints muted                                                     |
| `predictive`              | `#45454B` | `#C4C4CB` | -          | derived: ghost text faint                                                      |

### 7.4 Players (8)

Cursor colour; `background` is the cursor at 30% (`4D`), `selection` as noted.

| Slot         | Dark cursor | Dark background | Dark selection | Light cursor | Light background | Light selection | Note                                                                                |
| ------------ | ----------- | --------------- | -------------- | ------------ | ---------------- | --------------- | ----------------------------------------------------------------------------------- |
| `players[0]` | `#85858C`   | `#85858C4D`     | `#8AB4F840`    | `#6B6B73`    | `#6B6B734D`      | `#2563C940`     | cursor read (Terminal/Diff caret `#85858C`); selection derived: link at 25%         |
| `players[1]` | `#D9B86C`   | `#D9B86C4D`     | `#D9B86C3D`    | `#9A6A12`    | `#9A6A124D`      | `#9A6A123D`     | derived: collaborator colour from the design palette; background 30%, selection 24% |
| `players[2]` | `#E8A0A0`   | `#E8A0A04D`     | `#E8A0A03D`    | `#BE3434`    | `#BE34344D`      | `#BE34343D`     | derived: collaborator colour from the design palette; background 30%, selection 24% |
| `players[3]` | `#7FC8A0`   | `#7FC8A04D`     | `#7FC8A03D`    | `#1E8450`    | `#1E84504D`      | `#1E84503D`     | derived: collaborator colour from the design palette; background 30%, selection 24% |
| `players[4]` | `#C79BF2`   | `#C79BF24D`     | `#C79BF23D`    | `#7E45C9`    | `#7E45C94D`      | `#7E45C93D`     | derived: collaborator colour from the design palette; background 30%, selection 24% |
| `players[5]` | `#7FB8E8`   | `#7FB8E84D`     | `#7FB8E83D`    | `#2A73B5`    | `#2A73B54D`      | `#2A73B53D`     | derived: collaborator colour from the design palette; background 30%, selection 24% |
| `players[6]` | `#8AB4F8`   | `#8AB4F84D`     | `#8AB4F83D`    | `#2563C9`    | `#2563C94D`      | `#2563C93D`     | derived: collaborator colour from the design palette; background 30%, selection 24% |
| `players[7]` | `#85858C`   | `#85858C4D`     | `#85858C3D`    | `#6B6B73`    | `#6B6B734D`      | `#6B6B733D`     | derived: collaborator colour from the design palette; background 30%, selection 24% |

Slot 0 is the local user. Note: `theme::apply_brand_colors` (`crates/theme/src/brand.rs`) currently overwrites slot 0 and links with an orange brand palette after the theme loads; it must be removed or re-pointed at these values (see section 9).

### 7.5 Accents (6, bracket/indent colours)

| #   | Dark      | Light     | Note                                                                        |
| --- | --------- | --------- | --------------------------------------------------------------------------- |
| 1   | `#D9B86C` | `#9A6A12` | derived: palette accents, order warning, error, success, purple, cyan, link |
| 2   | `#E8A0A0` | `#BE3434` | derived: palette accents, order warning, error, success, purple, cyan, link |
| 3   | `#7FC8A0` | `#1E8450` | derived: palette accents, order warning, error, success, purple, cyan, link |
| 4   | `#C79BF2` | `#7E45C9` | derived: palette accents, order warning, error, success, purple, cyan, link |
| 5   | `#7FB8E8` | `#2A73B5` | derived: palette accents, order warning, error, success, purple, cyan, link |
| 6   | `#8AB4F8` | `#2563C9` | derived: palette accents, order warning, error, success, purple, cyan, link |

## 8. Artboard to crate map

Every crate below exists under `crates/`. "Evidence" is a string or file found in that crate by grep (not guessed). Each row covers the Dark artboard and its `Light` twin. Shared primitives (`ui`: `context_menu`, `modal`, `popover`, `toggle`, `tooltip`, `tab`, `button/*`; `theme`; `picker`) are touched by phase 06 and apply to every row.

| Artboard (Dark / Light twin)         | Screens drawn                                                                                                | Crate(s)                                                                                                                                                                                                                                                               | Evidence                                                                                                                                                                                               |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `Main` / `MainLight`                 | title bar, activity rail, Source Control panel, terminal pane, Explorer, status bar                          | `title_bar`, `platform_title_bar`, `sidebar`, `git_ui`, `terminal_view`, `terminal`, `project_panel`, `workspace`, `agent_usage`, `activity_indicator`, `zode` (status bar items)                                                                                      | `git_ui`: "Commit Tracked"; `sidebar/src/rail_*.rs`; `workspace/src/status_bar.rs`; `zode/src/zode/status_bar_items.rs`                                                                                |
| `Menus` / `MenusLight`               | command palette, Account menu, New session menu, New (+) menu, floating launcher                             | `command_palette`, `sidebar` (Account menu: `rail_account.rs`), `zode_account_ui`, `agent_ui`, `workspace` (`pane.rs` New menu), `floating_pane`                                                                                                                       | `command_palette`: "Execute a command"; `sidebar`: "Manage Plan", "Sync Settings", "Pair a Phone", "Trusted Devices", "About Zode"; `agent_ui`: "permission prompts"; `floating_pane`: "Markdown Note" |
| `Panels` / `PanelsLight`             | Sessions panel, Devices panel                                                                                | `agent_ui` (`session_history/panel.rs`), `devices_ui`                                                                                                                                                                                                                  | `agent_ui`: "Search sessions"; `devices_ui`: "iOS Simulators"                                                                                                                                          |
| `Terminal` / `TerminalLight`         | split terminal, New menu, split handle                                                                       | `terminal_view`, `terminal`, `workspace` (`pane_group.rs`, `pane.rs`)                                                                                                                                                                                                  | `floating_pane`/`workspace`: "Split Right"; `workspace/src/pane_group.rs`                                                                                                                              |
| `Windows` / `WindowsLight`           | floating terminal window, Browser new tab, Database empty state                                              | `floating_pane`, `browser_ui`, `database_ui`                                                                                                                                                                                                                           | `browser_ui`: "Responsive"; `database_ui`: "No database connections"                                                                                                                                   |
| `Dialogs` / `DialogsLight`           | New Connection dialog, Settings (Appearance)                                                                 | `database_ui`, `settings_ui`                                                                                                                                                                                                                                           | `database_ui`: "Choose a Database"; `settings_ui`: "Window Opacity"                                                                                                                                    |
| `Database` / `DatabaseLight`         | table browser, query editor, history                                                                         | `database_ui` (+ `editor` for the query box)                                                                                                                                                                                                                           | `database_ui`                                                                                                                                                                                          |
| `Docker` / `DockerLight`             | containers list                                                                                              | `container_ui` (backend `container`)                                                                                                                                                                                                                                   | `container_ui`                                                                                                                                                                                         |
| `Container` / `ContainerLight`       | container detail: Logs, Inspect, Stats                                                                       | `container_ui`                                                                                                                                                                                                                                                         | `container_ui`                                                                                                                                                                                         |
| `GitHub` / `GitHubLight`             | Issues, Pull requests                                                                                        | `github_ui` (+ `github`)                                                                                                                                                                                                                                               | `github_ui`                                                                                                                                                                                            |
| `Git` / `GitLight`                   | Worktrees panel, Commits, Branch picker                                                                      | `git_ui` (`branch_panel`, `branch_picker.rs`, `worktree_picker.rs`), `git_graph`, `picker`                                                                                                                                                                             | `git_ui`: `BranchList`, "Create Worktree"; `git_graph` crate                                                                                                                                           |
| `Editor` / `EditorLight`             | Markdown source and preview, tabs                                                                            | `markdown_preview`, `editor`, `workspace`, `breadcrumbs`                                                                                                                                                                                                               | `markdown_preview` crate                                                                                                                                                                               |
| `Dialogs2` / `Dialogs2Light`         | Create Worktree, Quick open, About                                                                           | `git_ui` (Create Worktree), `file_finder`, `zode` (About)                                                                                                                                                                                                              | `git_ui`: "Create Worktree"; `file_finder`: "Search project files"; `zode`: "About Zode"                                                                                                               |
| `Tools` / `ToolsLight`               | Usage popover, Project Search, Debugger                                                                      | `agent_usage`, `search`, `debugger_ui`                                                                                                                                                                                                                                 | `agent_usage` (status bar usage); `debugger_ui`: "debug.json"; `search`: "Collapse All"                                                                                                                |
| `ContextMenus` / `ContextMenusLight` | Explorer, Tab, "Show on the Rail", Status bar items, Container runtime, Keep display awake, Language servers | `project_panel` (Explorer), `workspace` (`pane.rs`: "Pin Tab", "Close Others"; status bar), `sidebar` (`context_menu.rs`), `container_ui` (runtime), `zode` (`status_bar_items`: "Keep display awake"), `keep_awake`, `language_tools` (`lsp_button.rs`)               | strings as listed                                                                                                                                                                                      |
| `Overlays2` / `Overlays2Light`       | Reminders, Remove confirm (type `prune`), Create Worktree (branch mode)                                      | `reminders_ui`, `container_ui`, `git_ui`                                                                                                                                                                                                                               | `reminders_ui`: "Focus timer", "Show reminders as"; `container_ui`: "prune" confirm                                                                                                                    |
| `Code` / `CodeLight`                 | editor + Explorer + folder context menu, tabs, breadcrumb, info bar                                          | `editor`, `project_panel`, `workspace`, `breadcrumbs`, `ui`                                                                                                                                                                                                            | crate listing                                                                                                                                                                                          |
| `Diff` / `DiffLight`                 | split diff, Source Control list, commit box                                                                  | `git_ui` (`project_diff.rs`, `git_panel`), `buffer_diff`, `editor`                                                                                                                                                                                                     | `git_ui/src/project_diff.rs`                                                                                                                                                                           |
| `Account` / `AccountLight`           | recovery key, enter key, sync settings, trusted devices, pair a phone, other Zodes, environment files        | `zode_env_sync_ui` (recovery key, env files), `zode_sync` (sync settings), `remote_control` (`pairing_modal.rs`, `qr_pairing_modal.rs`, `trusted_devices_modal.rs`), `zode_account_ui`, `recent_projects` / `execution_host` ("Open a Zode"), `sidebar` (entry points) | `zode_env_sync_ui`: "Recovery Key", "Environment Files"; `remote_control`: "Pair a Phone", "Trusted Devices"; `zode_sync`: "Sync Settings"                                                             |
| `Sync` / `SyncLight`                 | Fetch/Pull/Push menu, git output tab, tooltip, toasts                                                        | `git_ui` (`remote_output.rs`), `notifications` (`status_toast.rs`), `workspace` (`toast_layer.rs`), `ui` (tooltip)                                                                                                                                                     | `git_ui`: "Force Push", "Synchronized with remotes"                                                                                                                                                    |
| `Workspace` / `WorkspaceLight`       | project rail menu, Change Initials, Change Colour, Remote control popover, Project footprint popover         | `sidebar` (`project_menu.rs`, `project_actions.rs`), `workspace` (`project_avatar.rs`, `project_logo.rs`), `remote_control` (`indicator.rs`), `project_footprint`, `process_footprint`                                                                                 | `sidebar`: "Change Initials", "Change Colour", "Remove Project", "Reveal in Finder"; `project_footprint` crate                                                                                         |
| `AppIcon` (Dark page only)           | brand mark "Agent Cube"                                                                                      | no crate: icon assets in `crates/zode/resources/` (`macos/app-icon*.png` on the macOS grid; `app-icon*.png` and `windows/app-icon*.ico` cropped to the tile by `script/generate-app-icons`; `Document.icns`); wired by `crates/zode/build.rs`                          | `ls crates/zode/resources`                                                                                                                                                                             |

## 9. Not in the design, conflicts with the code, and the rule to follow

### 9.1 Things the design leaves out

| Gap                                                                                                   | Rule for later phases                                                                                                                                                                                                                                                                                                                                       |
| ----------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| File and folder icon set                                                                              | The design draws one generic folder outline and one generic file outline (15px, stroke 1.8, tinted per name) plus text glyphs (`TS`, a flask, an atom). Phase 12 designs the set. Until then keep the current icons and only recolour.                                                                                                                      |
| UI icons                                                                                              | Placeholder Unicode glyphs (`⌕ ⚙ ⟳ ⤢ ✕ ⑂ ▣ ✳`). Keep Zode's existing icons from `assets/icons`; take only colour (`muted` resting, `text` active), size (18 rail, 14-15 menus, 13 inline search/refresh) and stroke (1.7-2). The few real SVGs (search circle, refresh arrow, check, folder, file, db, globe, box, bug) confirm 1.7-2 stroke, round caps. |
| Agent and brand logos in menus                                                                        | Drawn as `✳`/text only. Keep the existing logos.                                                                                                                                                                                                                                                                                                           |
| Disabled states                                                                                       | Only primary button and menu item are drawn (1.6). Apply the same rule (`text.faint`, flat `bg.raised`, `border`) to other controls.                                                                                                                                                                                                                        |
| Pressed state                                                                                         | Not drawn. Use `element.active` / `ghost_element.active` from 7.2.                                                                                                                                                                                                                                                                                          |
| Scrollbars, minimap, selection, search highlight, wrap guides, invisibles, inlay hints, bracket match | Not drawn. Values are derived in 7.2.                                                                                                                                                                                                                                                                                                                       |
| Window controls and macOS title bar                                                                   | Drawn as Windows text glyphs (`— ▢ ✕`) with menus inline on the left. The three 11 px dots in the floating window are not macOS traffic lights. Keep native controls and the existing macOS title-bar behaviour; restyle only the bar colours and height (40).                                                                                              |
| Word-level diff, conflict markers, blame                                                              | Derived in 7.2.                                                                                                                                                                                                                                                                                                                                             |
| Languages beyond TypeScript, SQL, markdown, git output                                                | Use the family rule in 7.3.                                                                                                                                                                                                                                                                                                                                 |
| Unified diff view                                                                                     | Only Split is drawn. Use the same row tokens.                                                                                                                                                                                                                                                                                                               |
| Hover for cards                                                                                       | Only border to `border.hover` is drawn (`.card:hover`).                                                                                                                                                                                                                                                                                                     |
| Motion                                                                                                | Only `.12s` colour/border transitions and a 1.08 scale on swatches. Do not add other animation.                                                                                                                                                                                                                                                             |
| Settings Theme section                                                                                | The artboard shows Theme Mode, Mode, Light Theme and Dark Theme dropdowns with `Light 2026` / `Deep Black`. The product rule overrides it: only `Zode Dark` and `Zode Light` exist, no theme extensions, no extra themes. Keep Mode (System / Light / Dark) and show the two fixed names; drop the Theme Mode dropdown and the theme pickers.               |
| Italic                                                                                                | Used for the preview-tab file name (Code) and recap text (Main). Keep both as drawn.                                                                                                                                                                                                                                                                        |
| Sample data                                                                                           | All names, hosts, repos, issue text, versions, session lines. Never ship them.                                                                                                                                                                                                                                                                              |

### 9.2 Conflicts found in the current code (phases must handle)

1. **Orange brand palette.** `crates/theme/src/brand.rs` (`BrandColors`, `apply_brand_colors`) paints accent `#FD5E04`/`#D04800`, solid buttons, selection and local cursor in orange. The design is monochrome and the primary button is a grey gradient. This overlay must be removed or re-pointed at the tokens here (affects `ui` 7 files, `sidebar` 3, `zode_account_ui`, `theme_settings`, `reminders_ui`, `agent_usage`, `agent_ui`).
2. **Fonts.** `assets/fonts/inter` has Regular and SemiBold only (no Medium 500, no Bold 700); `assets/fonts/jetbrains-mono` has Regular and Bold only (no Medium 500, no SemiBold 600). The design uses Inter 400/500/600/700 and JetBrains Mono 400/500/600. Phase 04 must add the missing weights (SIL OFL, licences are already present).
3. **Theme names.** `crates/settings_content/src/theme.rs` defaults are `Dark 2026` / `Light 2026`; `crates/ui/src/styles/brand.rs` and `crates/onboarding/src/basics_page.rs` mention them. Phase 02 renames them `Zode Dark` / `Zode Light`.
4. **Key count.** Phase brief says 150 + 44; the file has 147 flat + 3 object keys (150 under `style`) and 45 syntax keys. This document covers all of them.
5. **Tree row height.** Main implies about 28 high rows, Code draws 25. This file uses the explicit 25 / 12.5px / indent 16 (Code) as the target.
6. **Rail indicator.** Main draws 3 x 16 at top 10; the Workspace artboard draws 3 x 18 at top 9 for the project tile. Use 3 x 16 for rail buttons and 3 x 18 for project tiles.
7. **Agent TUI in the terminal pane.** The Main artboard shows an agent transcript with its own styling (`Takumi`, token meters). That is terminal output, not Zode UI; phase 13 owns the agent view.
