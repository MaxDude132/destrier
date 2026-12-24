# Graphics

The `graphics` module was designed with Maxime one question at a time on 2026-12-18, to draw desktop and web apps with one engine and one program. Seven questions were decided before anything was built.

## Scenes first, widgets later

An app draws a scene of shapes and solids; buttons, text fields and layouts are not part of this module yet. A widget toolkit (focus, text input, accessibility, layout) is a project of its own, and it is best built on a working renderer, as a later layer over the same scenes. Pages already have HTML for forms.

## 2D and 3D from the start

A 3D view is an item of a 2D scene, drawn where it stands among the 2D items. Both share one renderer, one draw list and one GPU pass order from the first version, so neither is bolted on later: a 3D game has a 2D overlay, and a 2D editor can show a 3D preview.

## The Elm architecture, like pages

```text
fun draw(game: Game) -> Scene<Msg> { ... }
fun update(game: Game, message: Msg) -> Step<Game, Msg> { ... }
App(Game(), draw, update, on_frame = Msg.Frame).start()
```

An app is a state, a pure `draw` and a pure `update`, exactly like a [page](browser.md): [nothing changes](immutability.md) in Destrier, so a scene graph of objects moved in place, the usual engine design, would not fit. Frames are messages like any other event, so a test can drive an app frame by frame (`app.test().frames(60)`) with no window and no clock. Redrawing the whole scene each frame is affordable because the scene is turned into a flat list of numbers once, and the GPU draws it.

## WebGPU on both sides

The renderer speaks one GPU API, WebGPU, everywhere: through wgpu-native on the desktop (Vulkan on Linux, Metal on macOS) and through the browser's own `navigator.gpu` in a page. One API means one set of pipelines and shaders' behaviour to get right. OpenGL was rejected as old and deprecated on macOS; Vulkan and Metal directly would be two renderers. Browsers without WebGPU draw with WebGL2 (see below).

The renderer is C in the runtime (`runtime/graphics.c`), like the SQL and HTTP parts: the scene's encoding into triangles is the same C compiled into the program on the desktop and into WebAssembly in a page. Calling the GPU through Destrier's [C library calls](../language/foreign.md) was rejected: they take no structs and no callbacks, which WebGPU needs everywhere, and pages refuse foreign libraries. The Rust `wgpu` crate was rejected too: its web side needs `wasm-bindgen`, which does not fit Destrier's wasm32-wasi build.

SDL3 and wgpu-native are **loaded when the app starts**, not linked: a program that never opens a window needs neither, `dst` itself does not ship them, and the same build runs on any machine that has them. (The design first said they would be linked statically; loading them was simpler for the first stage and is kept until apps ship as bundles, a later stage.)

## SDL3 for windows

SDL3 opens the window and gives keys, the pointer and resizes on Linux (X11 and Wayland) and macOS, and will give sound in the `sound` module. GLFW was rejected: it has no sound and no touch input, so a second library would be needed for both.

## Numbers between the program and the GPU

`draw` gives a scene, which the module turns into a draw list, a `List<Float>`, kept in the program's memory as plain numbers. The runtime and `destrier.js` read it there, with no JSON or text in between: pages send JSON because the DOM is text, but a frame of a game is drawn 60 times a second.

## Images read when the program is built

`asset("images/hero.png")` reads its file when the program is built and keeps the bytes in the program, on the desktop and in the page alike. The design first had the web build copy images beside the page and load them before the first frame; one rule for both was simpler, a missing image became a build error instead of a blank sprite, and a page had nothing to wait for. Large games may want images loaded later; `Bytes` read at run time already draw the same way.

## One atlas, lit on the GPU

Every image a frame draws goes into one texture, so 2D sprites and textured solids are drawn with the same pipeline and the same bind group, in as few draws as a scene with no images. Light moved from the CPU (one color a side in stage 1) to the fragment shader (Blinn-Phong for each pixel): highlights and lamps need it, and the shader is the same WGSL text on both sides.

One layer of 2048 by 2048 pixels was too small for an app with a few large pictures: those that did not fit took the place of the others, in each frame again. The atlas is now up to eight layers of a texture array, made one at a time as they are needed. A larger single texture was set aside: 2048 is the only size every phone with WebGL2 is sure to have.

## Shapes sent as numbers

The runtime first turned everything into triangles. A rounded rectangle was then some 1,600 vertices of 80 bytes, and a screen of cards cost more to send than to draw. Rectangles, circles, sprites, letters and the pieces of lines are now one row of 64 bytes each, which the GPU places as a quad; the fragment shader works out from the distance to the outline how much of a pixel the shape covers. The edges are as smooth as the 4 samples made them, or smoother, at every size. Polygons and paths are still cut into triangles.

In 3D, a shape's corners are stored once with a list of which three make each triangle, and what moves is where its copies are. A model's joints follow the same way: the processor works out some matrices, the GPU moves the points.

What is not seen is left out before the GPU hears of it: solids outside the view (unless their shadow may show), sides too small to tell apart, a shadow map in which nothing moved, a frame like the one before. None of it is an option, as it does not change the picture. The one option that does, `max_pixel_ratio`, is off unless the app asks.

## Clicks where the GPU draws

A click on a 3D scene is tested against the triangles the runtime made to draw it, not against boxes or spheres worked out again in Destrier: what the player sees under the pointer is what is clicked, a model's own shape included, and the same C finds it in a window, in a page and in `app.test()`. The scene is encoded again for the click (images left out), which is cheap next to a frame; a solid without `on_click` still hides what is behind it.

## Models as bytes

The design document named a `Model` handle. A model is plain `Bytes` instead, like an image: `asset("ship.glb")` gives it, and the runtime reads it once, the first time it is drawn, and keeps it, known by its bytes. That keeps scenes plain values (a test compares them, `scene_text` shows them) and needs no handle type in the module.

## WebGL2 where WebGPU is missing

WebGPU is not in every browser yet (Firefox on Linux, older Safari, some phones), while WebGL2 is in all of them. A page tries WebGPU first, then WebGL2. The fallback lives only in `destrier.js`: the runtime already hands the page plain triangles, a block of lights per view and the atlas's changed rows, so a second drawer is one vertex layout, one uniform block and the shader written again in GLSL, with WebGL's depth range (-1 to 1) mapped from WebGPU's (0 to 1). Nothing moves to the program: clicks are found in C from the same triangles, so they agree with the picture whichever API drew it. Drawing every app with WebGL2 was rejected because it would give up WebGPU's lower cost per draw on browsers that have it. Having the program choose was rejected too, because the choice depends on the browser and not on the app. The desktop keeps wgpu-native, which picks Vulkan or Metal itself.

## Text drawn by the runtime

Text is laid out and drawn by the runtime, the same C on the desktop and in a page, so a label takes the same pixels everywhere and `draw` can measure it (`text_size`) to center it or fit a box around it. The browser's own text drawing was set aside for that reason: it would look different from the desktop and could not be measured from `draw`. Glyphs go into the atlas as signed distance fields (stb_truetype), drawn once each at 48 pixels to the em: the shader turns a distance into an edge one pixel soft at whatever size, turn or scale the glyph is drawn, so text needs no new pipeline, draws in the same batch as shapes and sprites, and stays sharp in 3D. One font, DejaVu Sans cut down to Latin, Greek and Cyrillic (62 KB), is in the runtime so that a label needs no file; any other font is a file's bytes, like an image. Shaping (ligatures, right-to-left scripts, emoji) needs HarfBuzz or a lighter shaper and is left for later; until then text goes left to right with the font's kerning.

A 3D label always faces the eye and is sized in metres: a name over a character or a price over a shelf reads from every side, and it is hidden by what stands in front of it, like the solids around it.

## Drawings in pages

A scene in a page is an element (`canvas(scene)` gives an `Html<M>`), not a second app: the page keeps one state, one `update` and one set of messages, and the scene is part of its view, like a list or a form. A separate app mounted in a page was set aside because two states would have to be kept in step by messages between them. The runtime draws the scenes after each patch of the page, with the same drawers as apps; clicks are found in C from the same triangles and come back as the scene's own messages, so `on_click` means the same in a window and in a page. A drawing is drawn only when the page's view changes, so a still drawing costs nothing.

## Sound mixed by the runtime

Sound is a module of its own (`sound`), as decided with the design, because pages and programs without a window use it too: its commands are plain values that an app's and a page's command lists take as they are, the way a string is a piece of a page. The runtime decodes and mixes every sound itself, in C, on the desktop and in a page alike, so a file plays the same everywhere and needs no decoder from the browser (Ogg Vorbis is not in every browser's). SDL3 or Web Audio only take the mixed samples. Named channels replace a handle for each sound playing: with `update` pure, a handle would have to come back as a message before it could be stopped, while music on `"music"` is stopped or turned down by its name. Ogg files are decoded while they play, so music stays small in memory; WAV files are read in place.

In a page, the mixer runs on the page's thread and its samples are queued a little ahead (0.15 s) of Web Audio's clock, as pieces of 2,048 frames. An AudioWorklet would make it steadier when the page is busy, but needs the program's memory shared with a worker thread; it is left for when a page needs it.

## Apps handed out as bundles

An app is a native program that loads SDL3 and wgpu-native when it starts (`dlopen`), so `dst` itself never needs them. To hand an app to people, `dst bundle` puts the two libraries beside the program, where it looks first: in `Contents/Frameworks` of a macOS `.app`, beside the program in a Linux folder. Linking them in statically, as the design first said, was set aside: wgpu-native ships as a shared library for each system, SDL3's static build pulls in every system library it might use, and `dst` would have to carry both for every platform it builds on. A bundle holds only what its program loads, found by the library names in the program itself (a program that only plays sounds takes SDL3 alone).

The icon is one square PNG. macOS reads PNG images inside `.icns` files and scales the largest it has, so the bundle stores the PNG as it is rather than making every size; Linux menus take the PNG itself. A `.desktop` entry cannot name files relative to itself, so the Linux folder carries `install.sh`, which writes the entry with the paths where it copied the app. Windows is not a platform Destrier builds for (its runtime needs POSIX); the same app runs in a browser.

`dst dev` on an app opens its window and opens it again after each save, as it restarts a server: the app starts from its first state, since a program's state cannot outlive the program.

## Data kept between runs

Apps keep data with the commands pages already have, `save`, `load` and `remove`, so that a game's code moves between a page and an app unchanged, and so that `update` stays pure: `load`'s value comes back as a message. The runtime does them after the update, in local storage in a browser and in one file per key on the desktop; `load` is answered at once (local storage and small files are quick), as the next message. A key is a file of its own, written to a new file and renamed, so that a save never leaves half a file and several keys never compete for one. The data folder is named after the app's title, the one name every app has; `DESTRIER_APP_DATA` sets it for tests and for apps that want their own place. In tests, storage is a map in the test, filled in as the test starts, so that loading an old save is a test like any other.

## The clock and time away

`update` is pure, so it cannot read the clock; `clock(done)` reads it as a command, like `load`, and a test sets the time it gives. Being shown and hidden are events like a key or a click, so an app saves when it is hidden and reads the clock when it is shown. `on_show` also comes as the app starts, so that a cold start and a return go through one path. The time away is counted from the clock, not from frames: a hidden page gets no frames, and the first frame after a return gives a frame's seconds, so code run each frame never sees a gap of hours. Sounds wait while the app is hidden, as a phone expects.

## Timers as part of the state

A one-off timer is a command, `after`, as in pages. A repeating one is not: `every` is a function of the state, read after each update, as Elm's subscriptions are. The state says which timers it wants (a game ticks only while it runs), so there is no timer to name, keep and stop by hand, and a test sees the timers from the state alone. The runtime keeps each period at a steady rate, a period after the last tick was due, and starts afresh when it fell behind, so that a laptop waking or a tab coming back gets one tick, not hundreds; the time away comes from `clock` and `on_show`. Without `on_frame`, the native loop sleeps until the next event or timer, so an idle game ticking once a second draws once a second.

## What comes next

Widgets. The plan, with the reasons for each choice, is in the design document of 2026-12-18; each stage is its own change.
