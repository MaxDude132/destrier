# Scriptorium

A cozy medieval idle game written in Destrier with the `graphics` module. Tap the page to write lines; every ten lines make a page, sold at once as a manuscript for silver. Hire monks to write for you, buy better quills and vellum, and come back later to see what they wrote while you were away.

Built against **Destrier 1.1.0**.

## Run it

```text
dst run games/scriptorium/scriptorium.dst                  # a desktop window (needs SDL3 and wgpu-native)
dst build --target web games/scriptorium/scriptorium.dst   # a page in scriptorium-web/
cd scriptorium-web && python3 -m http.server 8000          # then open http://localhost:8000 (on a phone: your machine's address)
dst test games/scriptorium                                 # the rules, saving and time away
```

## What is in it

| Part | Where |
| --- | --- |
| Tapping, pages, selling, monks, upgrades, time away, save migration | `scriptorium/economy.dst` (pure rules) |
| Messages, loading, autosave every 10 s and on hide, the clock | `scriptorium/world.dst` |
| The room, the page, the window's sky, lists, the "while you were away" card | `scriptorium/view.dst` |
| Tests | `scriptorium/tests.dst` |

- **Tap**: 1 line (Goose Quill x2, Swan Quill x2 again). 10 lines = 1 page, sold for 4 x vellum x gold silver.
- **Monks**: Novice / Scribe / Illuminator / Master Copyist cost 15 / 120 / 1,200 / 15,000 silver (x1.15 per one owned) and write 0.5 / 4 / 30 / 250 lines a second.
- **Upgrades**: Goose Quill, Swan Quill, Fine Vellum (x1.5), Uterine Vellum (x2), Gold Leaf (x2, after the first Illuminator), Strong Tea (Novices x2, after the first Novice).
- **Time away**: counted from the save's time with `clock`, up to 8 hours, and shown in a card.
- **Save**: the ledger as JSON under `scriptorium-ledger`, with a `version`; `migrate` brings older versions up. An unreadable save is kept under `scriptorium-ledger-unreadable` instead of being written over.
- **Day and night**: the window's sky, the sun or moon, and the room's light follow the local hour.

## What Destrier 1.1.0 is missing for it

1. **The app's size at start.** `on_resize` is only sent when the window or page changes size, and the start event does not pass the size on, so `draw` assumes 400 x 760 until the first resize. On a phone 390 pixels wide the right edge is cut off until the page is resized. Sending `on_resize` (or giving the size to `on_show`) at start would fix it.
2. **The local time zone in a page.** `Zone.local()` reads `/etc/localtime`, which a page does not have, so in a browser the game falls back to UTC and the day/night cycle is off by the player's offset. The page could pass `Intl.DateTimeFormat().resolvedOptions().timeZone` or the offset from `Date.getTimezoneOffset()`.
3. **Trigonometry.** `Float` has no `sin`, `cos`, `atan2` or `pi`. The candle flicker and monks' nodding use a triangle wave, and the sun's path is a parabola.
4. **`clip` is not in 1.1.0** (it is on `main`), so the window's sky is drawn with shapes that stay inside its frame rather than clipped.
5. **No mantissa/exponent number.** Silver is a `Float` (to about 1.8e308), which is enough for this MVP; a later prestige loop may want a big number type.
6. **No sound files yet.** The `sound` module is there; the game needs a few `.ogg` files (quill scratch, coin, bell).
