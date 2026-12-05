# The look of Open Explorer

The parts every screen is made of, with the helpers that draw them (`crates/app/src`). Use the
helper; copy its values only when none fits, and then add the new part here.

## Surfaces

| Part | Look | Helper |
|---|---|---|
| Page | the page colour of Options | `ui::opt_page_fill`, `ui::opt_page_color` |
| Card | grey a step off the page, radius 10, no border | `ui::opt_card(k, key)`, `ui::opt_surface(k, el)` |
| Line between rows | 1 pt, inset 16 pt from the card's edges | `ui::opt_divider(k)` |
| Group | small grey label over a card, optional note under it | `ui::opt_group(k, label, card, note)` |
| Page title | 18 pt semibold, groups 22 pt apart | `ui::opt_page`, `ui::opt_page_about` |
| Pop-up (menu, tip, list) | white in light, a step lighter than the page in dark, radius 10, faint 1 pt line, soft shadow | `ui::popup_surface(k, el)` |

Cards hold rows; rows never get their own borders. A list in a dialog is a card of rows with
dividers, not boxed items.

Every window's view ends with `ui::window_root(base, layer, page colour)`, never a bare
`rune_kit::root`: Rune draws the system's menus and tooltips light or dark by the root's fill,
so without it they follow Windows' theme, not the app's.

## Rows

| Row | Helper |
|---|---|
| Name and description left, a control right | `ui::opt_control_row(k, key, title, desc, control)` |
| A switch row | `ui::opt_switch_row`, the switch alone `ui::opt_switch(k, key, title, on, toggle)` |
| A form field: label left (150 pt), box right | `ui::acct_line(k, key, label, control)` |
| A sidebar item (Options, rule editor) | `ui::opt_nav_item`, `ui::opt_nav_row` |

Rows are 16 pt in from the card's sides. Words: `k.ty.text_small` for names, `text_xsmall`
muted for descriptions.

## Controls

- **A choice among a few**: a dropdown, never buttons side by side. `ui::Dropdown::new(key,
  title, open, choices, toggle, close).build(k, menus)` with `ui::OptChoice`
  (`.danger()` for one that removes). Field 28 pt high, radius 7, white (light) with a faint
  border, chevron at the right; its menu has a check on the chosen one.
  The one exception is a **tile row**, for a choice the user makes often and recognises by its
  picture (the pane's layout: Details, List, Cards, Grid): tiles side by side sharing the row's
  width, 8 pt apart, 64 pt high, radius 7, a 20 pt icon over its `text_xsmall` name; faint grey
  at rest (`k.alpha(k.c.text_base, 0.05)`), a step stronger under the pointer, the chosen one
  in the Submit button's accent with white icon and words. `ui::choice_tile(k, key, glyph,
  words, chosen, pick)`, one per tile in a `row().w_full().gap(8.0)`.
- **A size among a few stops**: `rune_kit::Slider` with `.step(1.0)` over the stops, as wide as
  its panel (`.width(..)`: the slider takes a fixed width), `.hide_label()` with its catalog
  label and a catalog `value_text` per stop; under it one 14 pt Lucide icon per stop, centred
  under the stop (the knob of a Regular slider is 18 pt: a row `px(2)`, `justify_between`),
  `k.c.icon_muted`, the current stop's `k.c.text_accent`. As in the view popover
  (`ui::view_popover`).
- **On/off**: a switch (`opt_switch`), not a checkbox, in settings and filters.
- **Buttons**: `rune_kit::Button` — `Submit` for the one main action (one per view),
  `Neutral` for the rest; `ui::danger_button` for what can't be undone. A dialog's buttons sit
  at the bottom right.
- **Icons**: Lucide line icons from `icons.rs` (`icon24!`), 14–16 pt in rows, muted grey
  (`k.c.icon_muted`) unless they carry meaning. An icon button: `rules_ui::icon_btn`. A folder
  that is more than a folder carries a white badge on the app's yellow folder:
  `icons::FOLDER_LINK` (a Drive shortcut), `icons::FOLDER_LOCK` (an encrypted folder, whose
  step in the path bar has a grey padlock).
- **Text fields**: `rune_kit::TextInput`; inside a box drawn by the screen use `.plain()` and
  let the box take the focus ring (`k.c.border_focus`) and the error ring (`k.c.danger.fg`).
  A password field ends in the eye that shows it, `ui::eye_toggle(k, key, revealed, flip)`
  (`.revealed(..)` and `.trailing(eye)` on the field); a field in error takes `.invalid(true)`,
  the words in `text_xsmall` `k.c.danger.fg` under its card.

## Dialogs

| Kind | Look | Helper |
|---|---|---|
| Small (confirm, delete, new folder, quit, update) | 380–460 pt, a round badge (icon on a tint of its colour) by the title and note, cards under, buttons bottom right | `ui::small_dialog(k, key, title, note, glyph, ink, extra, lead, buttons, width, close, layer)`; deletes: `confirm_delete` |
| Page dialog (forms, lists, editors) | head with title (15 pt semibold) and an X, content, a foot under a line with the buttons | `ui::page_dialog(k, key, label, width, ui::dialog_head(..), content, ui::dialog_foot(lead, buttons, k), close, layer)` |
| Headless body (a sidebar edge to edge, as Options) | | `ui::bare_modal` |
| Batch rename's dialogs | page dialog with 20 pt sides | `rules_ui::rename_dialog`, `rules_ui::rename_button` |

Delete dialogs are small (380 pt): the user found large ones heavy. Esc and a press outside
close every dialog.

## Menus

- **Right-click menus**: `rune_kit::context_menu`, through `spaced(..)` and built with
  `menu_kit(k)` (ui.rs): white, radius 12, rows 28 pt with radius 7, faint border and
  separators, Lucide icons, shortcuts at the right in grey. Keep rows at 28 pt.
- **A menu under a button** (Match, Presets, a field's choices): `rules_ui::rename_menu`
  with `rename_menu_row` (name, a grey hint at the right, a check on the chosen one),
  `rename_menu_label` for group names and `rename_menu_line` between groups. Never a modal
  dialog for what is a list of choices.
- **A panel under a button** (the pane's view options): `ui::popup_surface` around a column
  ~360 pt wide with 12 pt sides, sections 12 pt apart under a `text_small_medium` title, a 1 pt
  `k.c.border_weak` line between them; tile rows, a stop slider, and switch rows (the words
  `text_small` left, `ui::opt_switch` right, the whole row pressable). Anchored `BottomEnd`
  under its button over a `rune_kit::scrim`; it swallows presses between its controls and
  closes on Esc itself (the window's key handler doesn't hear the layer's keys). It stays
  open while its controls are used.
- **A text field's menu** (Cut, Copy, Paste) is drawn by Windows and macOS unless the field
  sets `on_secondary_press`. To give it the app's menu, follow the address field
  (`ui::address_field_context`): the field stays open while the menu shows, and the focus goes
  back to it when the menu closes.

## Pills, chips and dots

Colours are macOS's system ones, vivid, the dark theme's a step lighter:
`ui::tone(k, Tone::Blue | Red | Green | Orange | Grey)` gives the colour (dots, icons), the
pill's fill and the words' colour on that fill.

| Part | Look | Helper |
|---|---|---|
| Status pill (an action or state in a table cell) | capsule 20 pt high, radius 10, tone fill, medium-weight words in the tone's ink | as in `sync_ui` (Ação) and the queue's Estado (fixed 170 pt, live words) |
| Count chip | capsule 22 pt, translucent macOS grey, an icon or dot in a tone, medium words | `ui::count_chip(k, key, glyph, words)`, `ui::tone_dot(k, tone)` |
| Small tag | Rune's `Badge` (Neutral, Accent, Subtle) for a count or label beside a title | `rune_kit::Badge` |

Meaning of the tones: blue copy/done/info, green running/copy back/success, red delete/error,
orange cancelled/warning, grey waiting/skipped/neutral.

## Tips (instructions out of the way)

Long instructions (how to create an app key, which permissions to tick) go behind an (i)
icon, not on the screen: `tips::tip(k, open, slot, key, tips::Body::new(title).about(..)
.step(..).codes([..]).link(label, url), layer)`. Resting the pointer shows it, a press pins
it (X or Esc closes), and names to type exactly (permissions, scopes) are monospace chips
that copy on a press. A short sentence can stay on the screen with `ui::acct_note`; a
security note with `ui::acct_lock`. A warning that must not be missed (a lost password loses
the files) goes in an orange strip under the cards: the triangle and the words on the orange
tone's fill, radius 10, `ui::warn_strip(k, key, words)`.

## Colour, size and spacing

- Colours from the kit (`k.c.*`) or `ui::tone`; translucent fills with `k.alpha(colour, a)`.
  Never a hard-coded grey: they break the dark theme.
- Radii: cards 10, dialogs `k.radius.md`, fields and dropdowns 7, menus 12, menu rows 7,
  pills 10–11.
- Dialog sides 18–20 pt, card rows 16 pt; groups 16–22 pt apart.
- Text: titles 15–18 pt semibold, rows `text_small`, descriptions and captions
  `text_xsmall`/`caption()` muted. Two weights in a view: regular and one emphasis.
- Empty space is part of the design, but a screen that is mostly blank rows was rejected
  (the queue's first proposal): fill the width with what matters, keep heights tight.

## What the user rejected (don't bring back)

- Pills in Rune's square `Badge` look, colored text without a fill, status dots alone.
- Dull, greyish colours in pills: use the macOS tones.
- A progress bar other than the boxed rounded one of the transfer queue.
- Big delete dialogs; long texts on the screen instead of tips.
- Full-width pills in wide columns (the queue's Estado uses a fixed width).
