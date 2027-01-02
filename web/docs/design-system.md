# Design system

Follow this for every new part of the page. The values live in `src/index.css`, and the shared parts in `src/ui/`. If this page and the code disagree, the code is right: correct this page.

**Do not bring in new sizes, corners, colours or icons.** When you follow a design from somewhere else, take its idea and its behaviour, and build it from what is here. If something is really missing, ask first, then add it here too.

## Colours

Black, white and cool greys, with orange as the only accent. Always use the names, never a fixed colour, because each has a light and a dark value.

| Name | For |
|---|---|
| `shell`, `bar`, `panel`, `canvas` | The page, the top bar, the side panels, the drawing |
| `raised` | Everything that floats |
| `track` | The ground of a field or a track |
| `line` | Borders and dividers |
| `ink`, `body`, `muted` | Titles and values, normal text, less important text |
| `--hover`, `--press` | Under the pointer, and pressed or open |
| `accent`, `accent-hover` | The main button, focus, and what is chosen |
| `accent-ink` | Orange text and icons. Plain `accent` is hard to read as text |
| `accent-soft` | The ground of something that is on |
| `good`, `warn`, `bad`, each with `-soft` | Results, warnings, errors |

Orange means "main action", "chosen" or "on". Do not use it as decoration. There are two exceptions: the light at the highest effort of the chat, and the draft of the AI with its pen, because it is not in the drawing yet.

## Corners

| Size | For |
|---|---|
| 12px, `rounded-xl` | Large boxes: dialogs, the search list, the open chat box |
| 10px, `rounded-[10px]` | Bars on the drawing: zoom, drawing aids, command line, messages, the chat bar at rest |
| 8px, `rounded-lg`, `.card` | Menus, small cards |
| 6px, `rounded-md`, `.control`, `.row` | Buttons, fields, rows, labels |
| 3 to 5px | Very small things: colour squares, keys, the handle of a slider |

- **Corners inside corners:** inner corner = outer corner - the gap between them. The chat box has 12px and a gap of 4px, so its buttons have 8px. Write it as a `calc()`, as `.prompt-tools` does.
- No pills. Only dots are round.

## Sizes

| What | Mouse | Finger |
|---|---|---|
| `--control`, the height of buttons and fields | 26px | 34px |
| `--row`, the height of rows in lists | 28px | 38px |

- A bar on the drawing is `--control` + 8px high, with a gap of 4px (`p-1`) around its buttons.
- Usual gaps are 2, 4, 6, 8 and 12px. A panel has 16px at its sides.
- Always use the variables, so touch screens get their larger size.

## Text

- Geist for text, and Geist Mono for numbers in columns, commands and typed values.
- 13px is the normal size. 12px (`text-xs`) is for details, labels and bars, and 11px for keys, badges and the row below a message in the chat. Nothing is smaller.
- Weight 500 for buttons and names, 600 for titles.
- On touch screens a text field has 16px letters, or Safari zooms in.
- Words are short and plain. A hover label is a name, not an explanation: "Effort".

## Icons

- Only from `lucide-react`. Never draw one by hand. There are two exceptions: our logo, and the icon of the AI in use. It is the one of the model, such as Claude, not of the program, such as Claude Code. It comes unchanged from [Lobe Icons](https://github.com/lobehub/lobe-icons), into `src/assets/ai/`. It has its own colour in the sidebar, and the colour of the icons beside it in the header. It is 12px, because it has no free edge as lucide's icons do. As long as no AI is ready, the page shows lucide's `Bot`.
- `size-3.5` (14px) as a rule, `size-3` for small arrows, and `size-4` for the main button.
- An icon without words needs a label: use `IconButton`.
- In a row of small text, such as below a message in the chat, an icon is as large as the text (11px) and has no ground: `.control.quiet`. Its button keeps the height of every other one.

## Things that float

`.floating` gives the ground and the shadow. There is one kind of shadow.

- A menu opens beside its button, and never leaves the window or its panel.
- A bar that grows does so from its own place. Its bottom edge stays where it is.
- Nothing that a person wrote disappears by a click somewhere else.
- When several things are at the bottom of the drawing, they stack in one column. They never cover each other.

## Movement

| What | How |
|---|---|
| Hover, press | 150ms |
| A menu or a window opens | `.pop`, 200ms |
| Something new comes in | `.rise`, 260ms, or `.swap` for a new tab |
| A panel opens or closes | `.panel-motion`, 320ms |
| Content that is in a new place | `slideFrom` in `src/ui/fluidSize.ts`, 260ms |
| The content of a box changes its height or width | `ref={fluidHeight}`, `ref={fluidWidth}`, 260ms |
| The view goes to a place | The glide in `canvas/glide.ts` |
| The AI draws | Its pen in `viewer/live/LiveDraft.tsx`, at most 240ms for each step, and never more than 0.9s behind the AI |

- **Everything that changes its size, or opens, closes or moves a panel, does so fluidly. It never jumps.** This also counts for a box that grows because its content changes, and for everything beside it that has to make room.
- It can turn around in the middle: a second click goes on from where it is now.
- While a person drags an edge, it follows the pointer at once, without a transition.
- `--ease-fluid` is the curve for everything that moves.
- Movement shows where something comes from or goes to. Something that moves again and again is only for a special state, such as the highest effort.
- Everything stands still with `prefers-reduced-motion`.
- Move with `transform` and `opacity` where you can, and keep 60 frames a second. Animate a real size only when the things around it must make room, and never paint the drawing again in each frame of it.

## Keyboard focus

A 2px orange outline. For a text field it goes around the whole field. A list keeps the keyboard in its field, and the arrow keys move a grey light through the rows.

## Parts to use

| For | Use |
|---|---|
| A normal button, one with a border, the main one | `.control`, `.control.outlined`, `.primary` |
| A button with only an icon | `IconButton` |
| Tabs | `Segments` |
| Pick one of a few, or another menu | `ChoiceMenu`, `Menu` |
| A menu that holds more than a list | `Menu` with `dialog` |
| A window, a small card on the drawing | `Dialog`, `FloatingCard` |
| A name with its value | `Fact` |
| Something that scrolls | `ScrollArea` |
| Loading, errors, a hint, a warning | `Loaded`, `Working`, `Problem`, `PanelHint`, `Caution` |
| A short message | `Toast`, through `notify` |
| A button that copies a text | `CopyButton` |
| A hover label, a shortcut | `tip()`, `Keys` |

## Before you say it is done

- Light and dark, English and Chinese, mouse and finger, and phone width.
- Every corner, height, colour and icon comes from this page.
- Nothing jumps to another size or place: open, close and change every part once, also quickly twice.
