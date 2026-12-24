# Zed Remote: design of the iPhone page

## Dials

- Variance 3: one column, predictable layout.
- Motion 3: only the button press, the rise of a request card and the frame following the keyboard; all stop under `prefers-reduced-motion`.
- Density 5: chat bubbles with room to breathe; tool calls are compact.

## Atmosphere

A messaging app: a light, airy grey background, grey bubbles for the agent and soft blue bubbles for the user, a round floating back button, a centred title with the status in a pill, and a floating composer card at the bottom.

## Signature: the action rail

Every agent action is a node on one continuous vertical line:

- completed: filled grey circle with a check;
- failed: red circle with a cross;
- running: blue ring with a dot;
- waiting for permission: dotted amber ring.

A group of finished calls is one node; opened, its calls continue on the same line.

## Palette

| Token | Light | Dark | Use |
|---|---|---|---|
| `--background` | `#f4f4f5` | `#0c0c0e` | page |
| `--surface` | `#ffffff` | `#18181b` | cards, composer |
| `--bubble` | `#e8e8eb` | `#26262a` | agent bubble, neutral buttons |
| `--bubble-user` | `#d8e5fa` | `#1e3459` | user bubble |
| `--text` | `#18181b` | `#f4f4f5` | text |
| `--muted` | `#5c5c65` | `#a1a1aa` | secondary text, completed nodes |
| `--accent` | `#2459c2` | `#74a0ea` | the only accent: send, links, "Al lavoro", running |
| `--warning` | `#8c5200` | `#e6a94b` | "tocca a te": permission and answer requests |
| `--danger` | `#b02c25` | `#f07a72` | errors, failed calls, suspicious requests, stop |
| `--rail` | `#8a8a92` | `#6a6a72` | the rail and field borders (at least 3:1) |

Text colours reach 4.5:1 on the surfaces they sit on; the rail and field borders reach 3:1.

Status colours: idle grey, working blue, waiting for permission or for an answer amber, error red. Each status also has its own icon in the list, so colour is never the only cue.

## Typography

Figtree (variable, 300–900, latin subset), served by Zed at `/figtree.woff2` because the page's Content-Security-Policy only allows fonts from the same origin. Licence: `figtree-OFL.txt`. Code and commands use the system monospace (`ui-monospace`, SF Mono on iPhone).

Sizes: 30/700 screen titles, 16–17 body and fields (17 keeps iOS from zooming into inputs), 14 tool titles in monospace, 13 secondary labels.

## Components

- Buttons are pills at least 44px tall and press to `scale(0.97)`.
- Permission card: neutral Rifiuta, accent Consenti, 14px apart. Consenti ignores taps for its first 0.7s, so a card that appears under a moving finger cannot be approved by that tap. When the request has suspicious characters the warning is red and Consenti is hidden.
- Answer card (`#input-request`): the same card; choices are bordered rows with custom radios and checkboxes, labels sit above fields and errors below them. Rifiuta and Invia stay pinned at the bottom of the card while its content scrolls; with the keyboard open the card shrinks with the frame.
- Loading shows placeholder bubbles; the empty list shows an icon tile and one sentence.

## Layout

Single column. The page never scrolls: the body is a fixed frame as tall as the visible area (`--app-height`: 100dvh, or the visual viewport while the keyboard is open), and only the `.scroll` element of the current view moves, without a scrollbar. The header and the dock sit outside it. The "Zed non raggiungibile" banner lives in the header.

The conversation is anchored above the composer like a chat, and stays at the bottom when the frame changes height. Requests from the agent and the composer share the dock at the bottom, which drops the safe-area padding while the keyboard is open. Sending keeps the keyboard open.

## Banned

Inter, pure black, purple or neon accents, more than one accent colour, generic spinners, motion other than transform and opacity (except the frame height, which follows the keyboard), emoji as icons.
