# Graphics: apps that draw

```destrier check
from graphics import App, Scene, Step, Key, Color, Point, Vector, Camera, Light, Material, Area, scene, rectangle, cube
from graphics import line, sprite, asset, image_size, scene_text, plane, mesh, sun, lamp
```

The `graphics` module writes apps that draw with the GPU: games, simulations, editors, visualizations. The same program opens a **window on the desktop** (`dst run`, `dst build`) or fills a **canvas in a page** (`dst build --target web`). Scenes mix **2D shapes and 3D solids** in one picture.

An app is built the way [pages](browser.md) are:

- a **state**, any value (usually a class);
- a **draw** function, pure, from the state to a **scene**: what the window shows;
- an **update** function, pure, from the state and a **message** to a `Step`: the next state and commands to run.

Frames, keys, clicks and resizes become messages. The runtime calls `update`, then `draw`, and the GPU draws the scene. Nothing in the program draws directly, and nothing waits.

> The module is built in stages. It has 2D shapes with outlines, lines, images and sprite sheets; boxes, spheres, cylinders and other solids, meshes and glTF models in 3D, with materials, textures, lights, shadows and fog; text (labels, paragraphs, measuring, labels in 3D); keys, the pointer, clicks on 2D shapes, text and 3D solids, and the window's title; in a browser it draws with WebGPU, or WebGL2 where WebGPU is missing. A scene can also be drawn inside a page, as one of its elements. Sounds are commands of the [sound](sound.md) module. `dst bundle` makes an app ready to hand out (see [Shipping apps](#shipping-apps)).

## A spinning cube

```destrier check
from graphics import App, Scene, Step, Key, Color, Point, Vector, Camera
from graphics import scene, group, polygon, rectangle, circle, scene3d, cube, sphere, title, quit

enum Msg {
    Frame { seconds: Float }
    Pressed { key: Key }
    Toggle
}

class Spin {
    angle: Float = 0.5
    speed: Float = 1.0
    turning: Bool = true
}

fun draw(spin: Spin) -> Scene<Msg> {
    scene(background = Color.hex("#1f2130")) {
        scene3d(camera = Camera(eye = Vector(2.5, 2.0, 3.5))) {
            cube(rotate = Vector(0.0, spin.angle, 0.0), size = 1.5, color = Color.hex("#e6812f"))
            sphere(at = Vector(0.0, 1.3, 0.0), radius = 0.3, color = Color.hex("#7fd18b"))
        }
        polygon([Point(40.0, 40.0), Point(200.0, 60.0), Point(90.0, 200.0)], fill = Color.hex("#33ccee"))
        group(x = 680.0, y = 80.0, rotate = spin.angle) {
            rectangle(x = -40.0, y = -40.0, width = 80.0, height = 80.0, fill = Color.hex("#3d6df2"), on_click = Msg.Toggle)
        }
        circle(x = 600.0, y = 480.0, radius = 30.0, fill = Color(1.0, 1.0, 1.0, 0.8))
    }
}

fun update(spin: Spin, message: Msg) -> Step<Spin, Msg> {
    match message {
        Msg.Frame { seconds } => if spin.turning {
            Step(spin.with(angle = spin.angle + spin.speed * seconds))
        } else {
            Step(spin)
        }
        Msg.Toggle => Step(spin.with(turning = !spin.turning))
        Msg.Pressed { key } => match key {
            Key.Space => Step(spin.with(speed = 0.0 - spin.speed), [title("Spinning cube (reversed)")])
            Key.Escape => Step(spin, [quit()])
            _ => Step(spin)
        }
    }
}

App(Spin(), draw, update, title = "Spinning cube", on_frame = Msg.Frame, on_key_down = Msg.Pressed).start()
```

This is `examples/spinning_cube.dst`. Run it in a window, or build it for the browser:

```text
$ dst run examples/spinning_cube.dst
$ dst build --target web examples/spinning_cube.dst
built spinning_cube-web
```

`spinning_cube-web/` holds `index.html`, the program's `.wasm` and `destrier.js`; serve the folder (`dst dev --target web examples/spinning_cube.dst` serves it and rebuilds on save; without `--target web`, `dst dev` opens the window and opens it again after each save). The canvas fills the page.

## Apps

`App(state, draw, update, ...)` takes the first state, the two functions, and:

| Parameter | Meaning |
|---|---|
| `title` | The window's title (the page's in a browser). Default `"Destrier"`. |
| `width`, `height` | The window's size in logical pixels; default 800 by 600. In a page the canvas fills the page. |
| `on_frame` | `(Float) -> M`: a message each frame (about 60 a second), with the seconds since the last one. Without it, the app is drawn again only after an event, and an idle app uses no CPU. |
| `on_key_down`, `on_key_up` | `(Key) -> M`: a key pressed or released (repeats are left out). |
| `on_key` | `(KeyPress) -> M`: every key press, repeats included, with the keys held: `KeyPress(key, shift, control, alt, meta, repeat)`; `press.shortcut()` is Control, or Command on a Mac. For text editing and shortcuts. |
| `on_text` | `(String) -> M`: text typed, as the system's keyboard layout makes it (accents and capitals included); not sent for shortcuts. |
| `on_pointer_down`, `on_pointer_up`, `on_pointer_move` | `(Point) -> M`: the mouse or a finger, in logical pixels from the top left. |
| `on_pointer` | `(Pointer) -> M`: the same with who points and how, after them: `Pointer(id, at, change, kind, button, moved, size)`. Two fingers have two `id`s, kept from the press to its end; `change` is `Down`, `Moved` or `Up` (a `PointerChange`), `kind` is `Mouse`, `Touch` or `Pen` (a `PointerKind`), `button` 1, 2 or 3 (left, middle, right; 0 for a move), and `moved` how far it went since its last event, which is all that changes while the pointer is locked. `size` is that of the app or drawing `at` is in. |
| `on_fullscreen`, `on_pointer_lock` | `(Bool) -> M`: the app came to fill the screen or stopped, and the pointer was locked or let go, whether the app asked or the person did (Escape ends both in a browser). |
| `on_preferences` | `(Preferences) -> M`: the device's preferences changed while the app runs (see `preferences` below). |
| `on_resize` | `(Size) -> M`: the window or page's size, once as the app starts (before `on_show`, and before the first frame), then each time it or its safe area changes. `size.safe` (`Insets`: `top`, `right`, `bottom`, `left`) is how far in from each side a phone draws over the app (its status bar, notch, rounded corners, home indicator or gesture bar): keep buttons and text inside, and let backgrounds fill the window. All 0 on the desktop; in a page, the browser's `env(safe-area-inset-*)`. |
| `on_wheel` | `(Point) -> M`: the mouse wheel or a touchpad turned, by so many pixels: a positive `y` asks to scroll down, a positive `x` to the right (a wheel's notch is about 50 pixels on the desktop; a page gives the browser's). `on_wheel_at` takes `(Point, Point) -> M`, with where the pointer is first. |
| `on_show`, `on_hide` | `M`: the app was shown (once as it starts, then each time it comes back) or hidden: the window minimized or restored, the page's tab left or opened again, the phone locked. The window closing and the page going away are hidden too: the last moment to `save`. Sounds wait while the app is hidden, and the first frame after it comes back gives a frame's seconds, not the time away. |
| `on_back` | `M`: Android's back button or gesture, which then does not leave the app (it leaves with `quit()`). Without it, back leaves the app. Never sent on iOS, the desktop or in a page. |
| `on_gamepad` | `(Gamepad) -> M`: what the gamepads do, numbered from 0 as they connect: `Gamepad.Connected(pad, name)` (those already there as the app starts too), `Disconnected(pad)`, `Pressed(pad, button)` and `Released(pad, button)`, and `Moved(pad, axis, value)` for a stick (-1 to 1, left and up negative) or a trigger (0 to 1). A `PadButton` is named by where it is, whatever its label (`South`, `East`, `West`, `North`, `Start`, `LeftShoulder`, `Up`...), and a `PadAxis` is `LeftX`, `LeftY`, `RightX`, `RightY`, `LeftTrigger` or `RightTrigger`. In a window on the desktop and on phones (SDL's gamepad mappings: Xbox, PlayStation, Switch and most others), and in a page through the browser's Gamepad API, which tells of a pad only once a button is pressed. |
| `every` | `(S) -> List<Every<M>>`: the repeating timers the state wants, read after each update; `Every(1000, Msg.Tick)` sends `Msg.Tick` every second. A timer runs while the state asks for it, at a steady rate (each tick a period after the last was due), without `on_frame`, and with no burst of missed ticks after the app was hidden. Between ticks an app without `on_frame` uses no CPU. |
| `windows` | `(S) -> List<Window<M>>`: the app's other windows, read after each update (see [Other windows](#other-windows)). |
| `run` | Commands done as the app starts, as if `update` had given them (`run = [load("save", Msg.Loaded)]`). |
| `on_drop` | `(Dropped) -> M`: files dropped on the window (or the page's canvas) from a file manager or the desktop: `files`, each a `PickedFile` (`name`, `bytes`, read whole, and `path`, the full path on the desktop, `""` in a page), and `at`, where they were let go. Not sent on phones. |
| `max_pixel_ratio` | `Float?`: the most device pixels drawn for each logical pixel, each way. A phone often has 3; an app that covers its screen many times over, or lights all of it, draws less than half as many pixels with `max_pixel_ratio = 2.0`, and its picture is stretched smoothly to the screen. `none` (all the device has) unless given. An app with a `canvas` has its own pixels. |
| `frame_times` | `true` shows, in the corner, how many frames a second the app draws and how many milliseconds its program takes for one (`update`, `draw` and telling the GPU what to draw, not the GPU's own time): see [What a frame costs](#what-a-frame-costs). |
| `canvas`, `canvas_whole`, `canvas_border`, `canvas_grow` | `Size?`: pixel art drawn on a canvas of this size (the least size with `canvas_grow`), shown scaled up by whole numbers; see [Pixel art](#pixel-art). |

`.start()` opens the window and runs the app until the window is closed or `update` gives `quit()`.

`update` gives a `Step(state, commands)`. The commands are:

- `title(text)`: sets the window's title (the page's in a browser);
- `quit()`: closes the window and ends the program (nothing in a page);
- `send(message)`: runs `update` again right away with `message`;
- `play(file)`, `stop(channel)` and `volume(level)` of the [sound](sound.md) module: sounds and music;
- `save(key, value, done)` (`done` optional), `load(key, done)` and `remove(key)`: data kept between runs (see below), and `persist(done)` and `persisted(done)` to keep it for good in a browser;
- `after(milliseconds, message)`: sends `message` once, later (the same as a page's `after`);
- `work(compute, done)`: works `compute()` out beside the app and sends `done` of its value, so that a long computation holds up neither the drawing nor the answers. In a window a thread does it, as many at once as the machine has cores; in a page a Web Worker (see [Long work](browser.md#long-work)). An `AppTest` does the work at once;
- `open_files(done, kinds = ["png", "jpg"], many = false)` and `save_file(name, bytes, done)`: the system's dialogs to open files and to save one (on Linux the desktop's portal, or zenity's GTK dialog). `done` gets the files chosen, each a `PickedFile` read whole (none when the person cancelled), or whether the file was written. In a page, the browser's file picker, which browsers open only right after a click or a key, and a download named `name` (`done(true)`). Not on phones (none chosen, nothing saved). An `AppTest` keeps the dialogs open in `dialogs` (`dialogs_open()` lists them as text); `choose_files(files)` and `confirm_save(saved = true)` answer the oldest;
- `copy(text, done)` and `paste(done)`: put text on the system's clipboard (`done`, optional, gets `false` when a page is not allowed to), and read it (`done` gets `""` when it holds none, or when a page is not allowed to read it);
- `fetch(url, done, method, body, headers)`: an HTTP request, as a page's `fetch`: `done` gets a `Fetched` (its `status` and `body`, or status 0 and the `problem`). It runs beside the app, which keeps drawing meanwhile. In a page the browser sends it; in a window the URL needs its server (`https://...`). A test lists the waiting fetches with `fetched()` and answers the oldest with `answer(status, body)`;
- `open_socket(url, on_event, protocols)`, `send_socket(url, text)` and `close_socket(url, code, reason)`: a websocket, as a page's (see [Websockets](browser.md#websockets)): `on_event` gets each `SocketEvent` (`Opened`, `Received`, `ReceivedBytes`, `Closed`). In a window the socket runs beside the app; texts sent before it opened go out once it has. A test lists what was asked in `sockets` (`"open wss://example.com/chat"`, `"send wss://example.com/chat hello"`, `"close wss://example.com/chat"`) and `socket_event(url, event)` gives the app an event from the server;
- `download(url, done)`: reads a file from the web as `Bytes` (an image for `sprite`, say), beside the app; `done` gets `none` when there is no answer or it is not a success;
- `open_url(url)`: opens a web page in the system's browser (a new tab in a page), `mailto:` and `tel:` in the system's app for them; other kinds of URLs are not opened (`opens(url)` says which are);
- `text_area(x, y, width, height, cursor)`: tells the system's input methods (for Chinese, Japanese, Korean...) where the text being typed is, so that their candidates show by it; `App.on_composing` gets the text one composes before it is typed (`""` when it ends);
- `window_icon(image)`: sets the window's icon (in its title bar and the task bar) from an image's `Bytes`, such as `asset("icon.png")`; nothing in a page, nor on macOS, where an app's icon is its bundle's;
- `access_tree(tree)`: tells screen readers what the window shows (see below); `App.on_access` gets what they ask for;
- `notify_at(id, at, title, body)`, `cancel_notification(id)`, `notifications_allowed(done)` and `ask_notifications(done)`: local notifications, the system's own, shown at `at`: on phones and from a Mac app bundle while the app is not running too (see [Phones](../tools/phones.md#notifications)); on Linux (through the desktop's notifications server, over D-Bus), Windows (the notification area's balloon, a toast on Windows 10 and later) and from a program run outside an app bundle on a Mac (`dst run`), when due while the app runs; in a page, while it is open;
- `haptic(feel)`, `share(text, title, files, done)`, `can_share_files(done)`, `save_secret(key, value)`, `load_secret(key, done)` and `remove_secret(key)`: the phone's haptic engine, its share sheet, and secrets kept in the Keychain or encrypted by the Android Keystore (see [The phone's features](device.md)); `app.test(secrets = ...)` and the test's `secrets` field keep them in memory;
- `position(done, precise)`, `take_photo(done)` and `pick_photo(done)`: where the phone is, and a photo taken or chosen (see [The phone's features](device.md)); a test answers them with `locate(answer)` and `photograph(answer)`;
- `rumble(pad, strength = 1.0, milliseconds = 200)`: shakes a gamepad, when it has motors (in a page, in browsers that can: Chrome and Edge);
- `fullscreen(on, done)`: fills the screen with the app, or gives the screen back; `done` gets whether it worked. Browsers do it only right after a click or a key;
- `pointer_lock(on, done)`: hides the pointer and keeps it in the app, for looking around with the mouse: `on_pointer` then gives only how far it `moved`, and `at` stays. Browsers do it only right after a click or a key, and a phone has no pointer to lock (`done(false)`);
- `preferences(done)`: reads the device's `Preferences`: `touch`, whether it is used mostly by touch (so that a game shows its buttons on the screen), and `reduced_motion`, whether the person asked the system for fewer movements;
- `clock(done)`: reads the wall clock and sends `done(time)`, an `Instant` of the [time](random-and-time.md) module. With `on_show`, it is how an idle game counts the time it was away: `Msg.Shown => Step(game, [clock(Msg.Now)])`.

### Video and sound files

`play_media(url, video = true, id = url)` plays a video or sound file of any kind the `ffmpeg` program reads (MP4, WebM, MP3, Ogg...), from a URL or a file, in the player `id`: `pause_media(id)` pauses it, `play_media` again plays on, `seek_media(url, seconds)` moves it, `stop_media(id)` stops it. A video's picture (640 by 360, letterboxed) is drawn with `sprite(media_picture(id), x, y, width, height)`; its sound goes to the speakers. `App(..., on_media = Msg.Media)` gets a `MediaState` when a player starts, pauses or ends, and a few times a second as it plays: `id`, `playing`, `ended`, `position` and `duration` (seconds), and `problem` (why it cannot play, empty when it can). The sound is the clock the pictures follow.

Players run on the desktop: in a page, use the `ui` module's `video` and `audio`, which the browser plays. They need `ffmpeg` and `ffprobe`: the folder `DESTRIER_FFMPEG` names, else the program's own folder (where `dst bundle` puts them), else the `PATH`.

### Screen readers

The [`ui`](ui.md#screen-readers) module tells screen readers about its widgets by itself. An app drawing its own scenes can do it with `access_tree(tree)`, the whole tree as text each time it changes: a first line `focus <id>`, then a line per node, its fields separated by tabs:

| Field | Meaning |
|---|---|
| id | A number, the same for the same node from one tree to the next. |
| parent | The parent's id; `-` for the root, the first line. A parent comes before its children. |
| role | `window`, `button`, `link`, `heading`, `paragraph`, `label`, `text_input`, `text_area`, `check_box`, `switch`, `radio`, `radio_group`, `option`, `slider`, `combo_box`, `list`, `list_item`, `menu`, `menu_item`, `dialog`, `status`, `image`, `video`, `audio`, `table`, `row`, `cell`, `navigation`, `header`, `footer`, `main`, `section`, `article`; anything else is a plain group. |
| box | `x y width height`, in the window. |
| level | A heading's level; 0 for none. |
| states | Letters: `f` takes the focus, `c` can be pressed, `t`/`o` toggled on/off, `d` turned off, `e`/`x` expanded/collapsed, `s` selected, `+` steps up and down. |
| label, value, tooltip | Text (a slider's value is between 0 and 1). |

A line `language <code>` after the first one (`language fr`) says which language the window speaks.

`App(..., on_access = Msg.Asked)` gets what a screen reader asks for: `"0 on"` when one starts listening (until then, there is no need to tell the tree), `"<id> press"`, `"<id> focus"`, `"<id> up"`, `"<id> down"` and `"<id> set <text>"` (a field's new text).

The window reaches the system's accessibility service (AT-SPI on Linux, NSAccessibility on macOS) through `libdestrier_access`, a library built with [AccessKit](https://accesskit.dev) and shipped beside `dst`, which `dst run` and `dst bundle` find there (or in the folders of `DESTRIER_GRAPHICS_LIBRARIES`). Without it, or in a page, nothing happens.

### Other windows

An app opens more windows by listing them in its state, as `every` lists timers: `App(..., windows = tools)`, where `tools(state)` gives a `Window` for each window to show. `Window(id, title, scene, on_close, width = 480.0, height = 360.0)` draws `scene` at `width` by `height` logical pixels. A window opens when the state first lists its `id`, follows its title and scene after each update, and closes when the state no longer lists it. Its close button sends `on_close`, and the window closes once `update` takes it off the list:

```
fun tools(state: Editor) -> List<Window<Msg>> {
    if !state.palette_open {
        return []
    }
    palette = scene(Color.hex("#f4f4f4")) {
        rectangle(16.0, 16.0, 40.0, 40.0, fill = Color.hex("#d33"), on_click = Msg.Pick(red))
    }
    [Window("palette", "Colors", palette, Msg.ClosePalette, width = 240.0, height = 320.0)]
}
```

The pointer acts on a window's drawings as on the main window's: `on_click`, hover, long presses and scroll areas (their ids shared by all windows). `on_pointer_down`, `on_pointer_move`, `on_pointer_up` and `on_wheel` hear only the main window. Keys and text go to `on_key`, `on_text` and the rest, whichever window they are typed in.

On the desktop (Linux, macOS, Windows) each is a window of the system, which the user moves and resizes; its scene keeps to its top left corner. In a page and on a phone, which have one window, each is a panel drawn over the app: a title bar that moves it, with a close button that sends `on_close`, over its scene (cut to the panel, or the screen when that is smaller). A panel does not draw the scene's 3D views. Captured frames (`DESTRIER_GRAPHICS_CAPTURE=shot.png`) draw the other windows off screen as `shot-<id>.png`.

In a test, `app.test()` opens real windows: `windows()` lists the ones open, `click_in(id, x, y)` and `tap_in(id, x, y)` click in one, and `close_window(id)` presses its close button. `app.test(panels = true)` draws them as panels instead, which `scene()` shows and `click(x, y)` reaches where they are.

### Keeping data between runs

`save(key, value)` keeps a string under a key, `load(key, done)` reads it back and sends `done(value)` (a `String?`: `none` when nothing is kept), and `remove(key)` forgets it. They are the same commands as a page's, so a game saves its state as JSON with `to_json` and reads it with `parse<T>`, and loads it at start with `run`:

```destrier
from graphics import App, Scene, Step, scene, save, load

enum Msg {
    Loaded { saved: String? }
    Earn
}

fun draw(ink: Int) -> Scene<Msg> {
    scene {}
}

fun update(ink: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.Loaded { saved } => Step((saved ?? "0").to_int() ?? 0)
        Msg.Earn => Step(ink + 1, [save("ink", "{ink + 1}")])
    }
}

app = App(0, draw, update, run = [load("ink", Msg.Loaded)])
print(app.test(storage = ["ink" -> "41"].to_map()).send(Msg.Earn).storage.get("ink") ?? "")
```

```text output
42
```

In a page, the data is in the browser's local storage, as a page's `save` keeps it. On the desktop, each key is a file of the app's data folder: `~/Library/Application Support/<title>` on macOS, `$XDG_DATA_HOME/<title>` (or `~/.local/share/<title>`) on Linux, named after the app's `title`, or the folder `DESTRIER_APP_DATA` names. A save is written to a new file renamed over the old one, so a crash leaves the old value or the new one, never half of one. `load`'s answer comes as the next message, right after the update that asked for it.

In a page, the browser may clear local storage on its own: Safari deletes what a site saved once it goes 7 days without a visit (unless it was added to the Home Screen), and other browsers do when the device is short of space. `persist(done)` asks the browser to keep the site's data for good (`navigator.storage.persist()`) and sends `done(true)` when it now does; `persisted(done)` only reads whether it does. The browser decides on its own (Chrome from how much the site is used, Firefox may ask the person, Safari more readily for a Home Screen app), so `false` is a normal answer: ask again later, such as on the next start, and a game can show a note ("Add to Home Screen to keep your progress"). A browser without the Storage API answers `false`. On the desktop, saved data is files of the app's data folder, so both answer `true`. In a test, `app.test(persistent = true)` says what they answer (`false` by default). Pages have the same commands, from `browser` and `ui`.

#### When there is no room

A browser gives a site about 5 MB, and a disk may be full. `save(key, value, done = Msg.Saved)` sends `done` of a `() ! String`: a success once the value is kept, or a failure saying why it is not ("the browser's storage is full"). What the key held before is still there then. Without `done`, a value that is not kept is lost in silence.

```destrier
from graphics import App, Scene, Step, scene, save

enum Msg {
    Keep
    Saved { answer: () ! String }
}

fun draw(status: String) -> Scene<Msg> {
    scene {}
}

fun update(status: String, message: Msg) -> Step<String, Msg> {
    match message {
        Msg.Keep => Step("saving", [save("song", "do re mi", done = Msg.Saved)])
        Msg.Saved { answer } => match answer {
            Failure(problem) => Step("not saved: {problem}")
            _ => Step("saved")
        }
    }
}

app = App("", draw, update)
print(app.test().send(Msg.Keep).state)
print(app.test(storage_full = true).send(Msg.Keep).state)
```

```text output
saved
not saved: the storage is full
```

A test's `storage_full = true` makes each `save` fail. `browser` and `ui` have the same `save` and the same tests.

### Keys

`Key` is an enum: `Left`, `Right`, `Up`, `Down`, `Space`, `Enter`, `Escape`, `Tab`, `Backspace`, `Shift`, `Control`, `Alt`, `Meta`, `Letter { letter }` (`"a"` to `"z"`, lowercase whatever the Shift key), `Digit { digit }`, and `Other { name }` for the rest (`"F1"`, `"Delete"`, ...). The same keys come in a window and in a page.

## 2D scenes

`scene(background = ...) { ... }` is what `draw` gives: a background color, then items drawn in order, each over the ones before. Coordinates are logical pixels, from the top left corner, y going down.

| Function | Draws |
|---|---|
| `rectangle(x, y, width, height, corner_radius, fill)` | A rectangle from its top left corner, its corners rounded by `corner_radius` pixels. |
| `circle(x, y, radius, fill)` | A circle around (`x`, `y`). |
| `ellipse(x, y, radius_x, radius_y, fill)` | An ellipse around (`x`, `y`). |
| `polygon(points, fill)` | A polygon through a list of `Point`s, convex or not (its sides should not cross). |
| `line(points, width, color, closed, dash)` | A line `width` pixels wide through the points, with round joins; back to the first point when `closed`. `dash` makes it dashed or dotted (below). |
| `path(start, segments, fill)`, `curve(start, segments, width, color)` | A shape, or a line, with curved sides (see [Curves](#curves)). |
| `sprite(image, x, y, width, height, part, tint, smooth, flip_x, flip_y, swap)` | An image, from its top left corner (see [Images](#images) and [Pixel art](#pixel-art)). |
| `label(text, x, y, size, color)`, `paragraph(text, x, y, width, ...)` | Text (see [Text](#text)). |
| `group(x, y, rotate, scale) { ... }` | Its items, scaled, turned by `rotate` radians (clockwise) and moved by (`x`, `y`), as one. Groups nest. |

Rectangles, circles, ellipses and polygons take an outline too: `stroke = Color.hex("#ffffff")` and `stroke_width = 3.0` (pixels, centered on the shape's edge; no outline by default).

A line or an outline can be dashed: `dash` on `line`, `stroke_dash` on the shapes, lists lengths along it, drawn and left out in turn and repeated from the start, as SVG's `stroke-dasharray`. `[6.0, 4.0]` draws 6 pixels, leaves 4, and so on; an odd count is taken twice (`[6.0]` is `[6.0, 6.0]`). Each dash ends round, so a dash of length 0 is a dot as wide as the line: `line(points, width = 3.0, dash = [0.0, 8.0])` is dotted, dots 8 pixels apart. The pattern goes on around corners and starts again with each line.

### Curves

`path` fills a shape that goes from `start` along a list of `Segment`s and back: `Segment.LineTo(to)` a straight side, `Segment.QuadTo(control, to)` and `Segment.CubicTo(first, second, to)` Bézier curves (as SVG's `Q` and `C`), `Segment.ArcTo(center, radius, start, end)` a piece of a circle between two angles in radians (from the right, clockwise on the screen; a straight side leads to it when the path is elsewhere). It is filled, outlined (`stroke`, `stroke_width`, `stroke_dash`) and clicked as a `polygon` is; its sides should not cross. `curve` draws a line along the same segments, with `line`'s `width`, `color`, `closed` and `dash`.

```destrier
from graphics import App, Scene, Step, Color, Point, Segment, scene, path

// A ribbon: two curves and a notched end.
fun draw(clicks: Int) -> Scene<Int> {
    scene {
        path(
            Point(0.0, 0.0),
            [
                Segment.CubicTo(Point(20.0, 10.0), Point(30.0, -10.0), Point(60.0, 0.0)),
                Segment.LineTo(Point(50.0, 10.0)),
                Segment.LineTo(Point(60.0, 20.0)),
                Segment.QuadTo(Point(30.0, 30.0), Point(0.0, 20.0)),
            ],
            fill = Color.hex("#8b1a1a"),
            on_click = 1,
        )
    }
}

fun update(clicks: Int, message: Int) -> Step<Int, Int> {
    Step(clicks + message)
}

// Inside the ribbon, then in its notch.
print(App(0, draw, update).test().click(30.0, 15.0).click(58.0, 10.0).state)
```

```text output
1
```

Curves are cut into straight pieces about 3 pixels long (`path_points(start, segments)` gives the points); scale a group up a lot and the pieces show.

### Shadows

`rectangle`, `circle`, `ellipse`, `polygon`, `path`, `label` and `paragraph` take a soft shadow, drawn under them: `shadow = DropShadow(color, x, y, blur)`, as CSS's `box-shadow` and `text-shadow`. The shape's outline (or the text's letters) is filled with `color`, moved `x` and `y` pixels and blurred over `blur` pixels (a Gaussian blur whose sigma is half of `blur`, as in CSS; `blur = 0.0` is a sharp shadow). By default a shadow is black at 35%, 4 pixels down, blurred over 8. Clicks go to the shape, never its shadow. Widgets' `shadow` and `shadows` in a window are drawn the same way.

```destrier
from graphics import App, Scene, Step, Color, DropShadow, scene, rectangle, label

fun draw(state: Int) -> Scene<Int> {
    scene(background = Color.hex("#f4ecd8")) {
        rectangle(20.0, 20.0, 160.0, 100.0, corner_radius = 8.0, shadow = DropShadow(blur = 16.0))
        label("Chapter I", 36.0, 40.0, size = 24.0, color = Color.hex("#3a2a1a"), shadow = DropShadow(y = 1.0, blur = 2.0))
    }
}

fun update(state: Int, message: Int) -> Step<Int, Int> {
    Step(state)
}

print(App(0, draw, update).test().scene_text())
```

```text output
scene #f4ecd8
  shadow #00000059 0,4 blur 16
    rectangle 20,20 160x100 corners 8 fill #ffffff
  shadow #00000059 0,1 blur 2
    text "Chapter I" at 36,40 size 24 color #3a2a1a

```

The blur is done once per shape and size and kept with the scene's images, so a shadow that does not change costs a picture like a `sprite`.

`Color(red, green, blue, alpha)` takes parts from 0.0 to 1.0 (sRGB; `alpha` 1.0 is opaque), and `Color.hex("#e6812f")` reads CSS notation (`#rgb`, `#rrggbb`, `#rrggbbaa`); `color.to_hex()` writes it back, as does `"{color}"`. Colors are compared with `==`, sorted (by red, then green, blue and alpha), and kept in sets and map keys. Shapes with an alpha below 1.0 blend over what is under them.

### Images

An image is the bytes of a PNG or JPEG file. `asset("images/hero.png")` reads one **when the program is built**, relative to the `.dst` file that names it, and keeps it in the program: the desktop program and the page need no files beside them, and a missing image is a build error. The path must be a string literal. An image from elsewhere (a file read at run time, a download) is `Bytes` too, and draws the same way.

```destrier
from graphics import Scene, Area, Color, scene, sprite, asset, image_size, scene_text

enum Msg {
    Tick
}

// A sheet of four frames, each 32 by 32 pixels.
fun blobs() -> Bytes {
    asset("images/blobs.png")
}

fun draw(frame: Int) -> Scene<Msg> {
    scene {
        // The whole sheet, at its own size.
        sprite(blobs(), x = 10.0, y = 10.0)
        // Frame `frame` of it, twice as big, reddened.
        sprite(blobs(), x = 10.0, y = 50.0, part = Area(frame.to_float() * 32.0, 0.0, 32.0, 32.0), width = 64.0, height = 64.0, tint = Color.hex("#ff8080"))
    }
}

size = image_size(blobs()) ?? panic("not an image")
print("{size.width} by {size.height}")
print(scene_text(draw(2)))
```

```text output
128.0 by 32.0
scene #000000
  sprite image 128x32 at 10,10
  sprite image 128x32 at 10,50 width 64 height 64 part 64,0 32x32 tint #ff8080

```

`sprite` draws an image at its own size in pixels, or at `width` and `height` when given; `part = Area(x, y, width, height)` draws only that rectangle of it (a frame of a sprite sheet); `tint` multiplies its colors. `image_size(bytes)` gives an image's size in pixels (`Size?`, none when the bytes are not a PNG or JPEG), read from its header.

The runtime packs the images a frame draws into one texture (an atlas of up to 8 layers of 2048 by 2048 pixels) the first time they are drawn, so that a scene of many sprites is drawn in one go; images are told apart by their bytes, so the same image drawn many times is copied once.

### Pixel art

Images are drawn smoothly: scaled up, their pixels blend into each other. Art drawn small to be shown big (a 12 by 16 monk at four times its size) wants each of its pixels a sharp square instead. `smooth = false` on a `sprite` draws it so: each pixel of the image a block of one color (nearest-neighbour sampling), never a pixel from beside its `part` (the next frame of the sheet does not bleed into it), and its edges moved to whole pixels of the window, so that every block is as big as the next. `Material(texture = ..., smooth = false)` does the same for a 3D solid's texture. `scene_text` shows such a sprite or material as `pixelated`.

`flip_x = true` mirrors a sprite left to right in its box (a monk walking the other way), `flip_y = true` top to bottom. `swap = [ColorSwap(from, to), ...]` replaces colors of the image: each pixel exactly `from` (its red, green, blue and alpha as bytes) becomes `to`, so that one sheet serves every rank of monk, each in its own robe, where `tint` could only darken them all. The runtime keeps a recolored copy of the image for each list of swaps it is drawn with.

Text is drawn from its font's outlines, smoothed: the edges of its letters blend into what is behind them, which a pixel font made on a grid of 5 or 7 pixels does not want. `crisp = true` on `label`, `paragraph` and `text_size` (or `TextStyle.crisp`) sets text for such a font: at a whole size (`size` rounded, and `spacing` and the line height), each letter drawn at that size without smoothing (each of its pixels fully the color or not at all) and on whole pixels, its advances rounded so that `text_size` and wrapping measure it as drawn. Give it the size the font was made for (or a whole multiple of it), as a TrueType or OpenType file: a pixel font is usually one, and an image of letters can be turned into one with a tool such as BitFontMaker. A 3D label takes `crisp = true` too: its `size` in metres becomes the whole number of pixels to the em it covers where it stands (so it grows and shrinks a pixel at a time as it comes near or goes away), and its letters are drawn without smoothing on whole pixels of the screen (or of the canvas), as deep as its center.

A whole game in pixel art draws on a small **canvas of fixed size**: `App(..., canvas = Size(180.0, 320.0))`. The app draws at that size, in art pixels, and the runtime draws its frame on a hidden picture of exactly that many pixels, without smoothing (a circle or a slanted line has hard steps, as hand-made pixel art does), then shows it scaled up by the largest whole number that fits the window, measured in the screen's own pixels: 180 by 320 on a phone of 1080 by 1920 device pixels is shown 6 times as big, each art pixel a square of 6 by 6, none bigger than the next. The canvas sits in the middle of the window, the rest filled with `canvas_border` (black by default). With `canvas_whole = false` it is scaled as much as fits instead, by any amount (blocks of unequal size, no border on one side). Everything the app is told is in art pixels: `on_resize` and `on_frame`'s window size give the canvas's size (and the safe area, the part of the canvas it covers), and pointer, click, hover and wheel positions are moved and scaled back onto the canvas (outside it, they fall below 0 or past its size). `app.test()` starts at the canvas's size. Sprites drawn with `smooth = false` and crisp text then line up with the art pixels. In a page, the canvas is sized by the device pixels the browser actually shows it on (a phone with a pixel ratio of 2.625 or 2.75 included), so the browser does not blur it when it shows the page.

Phones are taller than 9 by 16 nowadays (about 9 by 19.5), so a canvas of 180 by 320 leaves a wide border on most of them. With `canvas_grow = true`, `canvas` is the least size: the scale is picked as before, then the canvas grows to as many whole art pixels as the window holds at that scale, so the border is thinner than one art pixel. On a phone of 1170 by 2532 device pixels (390 by 844 at 3) a canvas of at least 180 by 320 is 195 by 422 at 6 times; on 1080 by 2400, 180 by 400. The app is told the grown size (`on_resize`, `on_frame`), again whenever the window changes, and lays out for it as it would for a window (a taller room above the ledger).

```destrier
from graphics import Scene, Color, ColorSwap, Area, scene, sprite, asset, scene_text

fun monks() -> Bytes {
    asset("images/blobs.png")
}

fun draw(facing_left: Bool) -> Scene<Int> {
    brown = Color.hex("#7a4b2a")
    blue = Color.hex("#2a4b7a")
    frame = Area(0.0, 0.0, 32.0, 32.0)
    scene {
        // A novice, four times as big, each pixel a sharp block.
        sprite(monks(), x = 10.0, y = 10.0, part = frame, width = 128.0, height = 128.0, smooth = false)
        // A scribe: the same sprite in blue, facing the other way.
        sprite(monks(), x = 150.0, y = 10.0, part = frame, width = 128.0, height = 128.0, smooth = false, flip_x = facing_left, swap = [ColorSwap(brown, blue)])
    }
}

print(scene_text(draw(true)))
```

```text output
scene #000000
  sprite image 128x32 at 10,10 width 128 height 128 part 0,0 32x32 pixelated
  sprite image 128x32 at 150,10 width 128 height 128 part 0,0 32x32 pixelated flip_x swap #7a4b2a->#2a4b7a

```

### Clips

`gradient(x, y, width, height, colors, angle, corner_radius, stops, radial, center_x, center_y)` fills a rectangle with `colors` blending into each other, spread evenly along `angle` (radians: 0, the default, from left to right; pi / 2 from top to bottom) as far as its corners, as CSS's `linear-gradient` does: a sky behind hills, light falling on a wall. It takes no clicks. `stops` places the colors (0.0 the start, 1.0 the end, one for each color; one with none goes halfway between its neighbours), and two colors at the same stop meet in a hard line. `radial = true` spreads them in circles from a center (`center_x` and `center_y`, parts of the width and height, 0.5 by default) out to the farthest corner, as CSS's `radial-gradient(circle farthest-corner ...)`.

`clip(x, y, width, height) { ... }` draws its items only inside that rectangle: what goes past it is cut off, as in a list that scrolls, and clicks outside it do not reach them. A clip in a group is moved, turned and scaled with it (as the box around it, when turned). Clips inside clips cut to both. `corner_radius` rounds its corners: what it holds is also cut to that outline (turned and scaled as drawn), as a card with round corners cuts the picture in it.

### Scroll areas

`scroll_area(id, x, y, width, height, content_width, content_height) { ... }` is a clip whose items scroll: they are drawn from the area's top left corner, moved up (and left) by how far it is scrolled, from 0 to the content's size less the area's (`content_width` and `content_height` are the area's own by default: no scrolling that way). The runtime keeps where each area is, by its `id`, so the app's state holds nothing for it:

- a finger or the mouse dragging it moves it once it went more than 10 pixels; let go while moving, it goes on, slowing down, and stops at either end;
- a press inside it clicks a drawing (`on_click`) only when let go without that drag, so a flick over a list of buttons buys nothing;
- the wheel or a touchpad over it moves it, and `on_wheel` does not hear it (outside every area, it does);
- the command `scroll_to(id, x, y)` moves it there (as far as it goes), `x` or `y` left as it is when not given.

```destrier
from graphics import App, Scene, Step, Color, Drawing, scene, scroll_area, rectangle, label, scroll_to

enum Msg {
    Hire { monk: Int }
    Back
}

fun monk(index: Int) -> Drawing<Msg> {
    rectangle(0.0, index.to_float() * 48.0, 320.0, 44.0, fill = Color.hex("#e8dcc0"), on_click = Msg.Hire(index))
}

fun draw(hired: List<Int>) -> Scene<Msg> {
    scene {
        label("Monks", 16.0, 8.0, on_click = Msg.Back)
        scroll_area("monks", 0.0, 40.0, 320.0, 400.0, content_height = 30.0 * 48.0, items = (0..30).to_list().map(monk))
    }
}

fun update(hired: List<Int>, message: Msg) -> Step<List<Int>, Msg> {
    match message {
        Msg.Hire { monk } => Step(hired.append(monk))
        // Back to the top of the list.
        Msg.Back => Step(hired, [scroll_to("monks", y = 0.0)])
    }
}

none_yet: List<Int> = []
test = App(none_yet, draw, update).test()
// A flick up: the list goes on to its end (in a test, at once); no monk hired.
flicked = test.drag(160.0, 400.0, 160.0, 100.0, steps = 3)
print(flicked.scroll_offset("monks").y)
// A tap hires the monk under it.
print(flicked.tap(160.0, 60.0).state)
print(flicked.tap(30.0, 15.0).scroll_offset("monks").y)
```

```text output
1040.0
[22]
0.0
```

In a test, `drag(from_x, from_y, to_x, to_y, steps)` presses, moves and lets go (a glide ends at once), `scroll_offset(id)` says where an area is, and a click inside an area needs `tap` (pressed and let go).

### Clicks

Each 2D shape takes `on_click = message`, and so does each 3D solid and model. A click (pointer down) goes to the **topmost** item under the pointer that has an `on_click`, whatever its group's place, then to `on_pointer_down` if the app has one. 2D shapes without `on_click` let clicks through.

### Hover and long press

The 2D shapes, `label`, `paragraph` and `sprite` also take `on_enter` and `on_leave`, sent when the pointer comes over the drawing and when it goes, and `on_hold`, sent when the drawing is pressed for half a second without the pointer moving more than 10 pixels: the long press a touch screen uses to show a tooltip. Each goes to the topmost drawing under the pointer that has it, found as clicks are (inside groups, turned and scaled), so a game does not repeat those hit tests in `on_pointer_move`. A drawing is known from one frame to the next by its place in the scene, so the pointer resting on it while it is drawn again sends nothing new. A drawing with `on_hold` sends its `on_click` when the press ends instead of when it starts, and only when it was no long press and the pointer did not move away, so a button can do one thing on a tap and show a note on a long press. The solids of a 3D scene take the three as well (`box(..., on_enter = Msg.Over(3))`), found under the pointer as their clicks are.

```destrier
from graphics import App, Scene, Step, Color, scene, rectangle, label

enum Msg {
    ShowNote
    HideNote
    Buy
}

fun draw(note: Bool) -> Scene<Msg> {
    scene(background = Color.hex("#20160e")) {
        rectangle(x = 20.0, y = 20.0, width = 120.0, height = 40.0, on_click = Msg.Buy, on_enter = Msg.ShowNote, on_leave = Msg.HideNote, on_hold = Msg.ShowNote)
        if note { label("Ink: what the monks write with", x = 20.0, y = 70.0) }
    }
}

fun update(note: Bool, message: Msg) -> Step<Bool, Msg> {
    match message {
        Msg.ShowNote => Step(true)
        Msg.HideNote => Step(false)
        Msg.Buy => Step(false)
    }
}

app = App(false, draw, update, width = 300, height = 120)
print(app.test().hover(40.0, 40.0).state)
print(app.test().hover(40.0, 40.0).hover(200.0, 100.0).state)
print(app.test().hold(40.0, 40.0).state)
```

```text output
true
false
true
```

In a test, `hover(x, y)` moves the pointer there and `hold(x, y)` presses there long, then lets go; `tap(x, y)` presses and lets go at once.

In a 3D scene, the click goes to the solid drawn **nearest** at the pointer, as the GPU draws it: the runtime encodes the scene as for drawing and finds the triangle under the pointer, so a model's own shape counts, not a box around it. A solid without `on_click` in front hides the ones behind it; 2D items after the 3D scene are over it and come first. `app.test().click(x, y)` finds 3D solids the same way.

### Text

`label(text, x, y, size, color)` draws text from its top left corner, a line for each `"\n"`; `paragraph(text, x, y, width, size, color)` also wraps it to lines at most `width` pixels wide, broken between words (a word wider than a line is broken where it does not fit). Both take `font`, `align` (`Align.Left`, `Align.Center` or `Align.Right`: how the lines sit in the text's box) `line_height` (how far apart lines are, times the size; 1.25 by default) `slant` (letters leaning right by that much of their height, 0.2 for italic, as the default font has no italic face) `spacing` (pixels added after each letter) and `crisp` (see [Pixel art](#pixel-art)). `size` is pixels to the em, as in CSS (16 by default). `text_size(text, size, font, width, line_height, spacing, crisp)` measures text as they draw it: the width of its widest line and the height of its lines, so that `draw` can center a label or fit a box around it.

```destrier
from graphics import Scene, Color, Drawing, scene, group, rectangle, label, paragraph, text_size, scene_text

enum Msg {
    Start
}

// A button whose label is centered in it.
fun button(text: String, x: Float, y: Float) -> Drawing<Msg> {
    size = text_size(text, size = 20.0)
    group(x = x, y = y) {
        rectangle(width = 160.0, height = 48.0, corner_radius = 10.0, fill = Color.hex("#3d5a80"), on_click = Msg.Start)
        label(text, x = 80.0 - size.width / 2.0, y = 24.0 - size.height / 2.0, size = 20.0)
    }
}

fun draw(score: Int) -> Scene<Msg> {
    scene {
        label("Score: {score}", x = 16.0, y = 16.0, size = 24.0, color = Color.hex("#f2cc8f"))
        paragraph("Click the button below to start a new game.", x = 16.0, y = 60.0, width = 200.0)
        button("Start", 16.0, 120.0)
    }
}

size = text_size("Start", size = 20.0)
print("{size.width.round()} by {size.height}")
print(scene_text(draw(3)))
```

```text output
49.0 by 25.0
scene #000000
  text "Score: 3" at 16,16 size 24 color #f2cc8f
  text "Click the button below to start a new game." at 16,60 width 200 size 16 color #ffffff
  group at 16,120
    rectangle 0,0 160x48 corners 10 fill #3d5a80 clickable
    text "Start" at 55.571,11.5 size 20 color #ffffff

```

Text is drawn with **DejaVu Sans** unless `font` gives the bytes of a TrueType or OpenType file (`font = asset("fonts/title.ttf")`). The default font is in every app that draws text (62 KB) and has Latin, Greek and Cyrillic letters and common punctuation; a character the font lacks is taken from the system's fonts, and shows as a "missing" box when none has it. Emoji show in their colors, sequences included (flags, skin tones, families). Letters join and change as their script and the font ask (Arabic, ligatures), with the font's kerning, and text read from right to left is, mixed text too: a line goes the way of its first letter, and `align` still says which side it is on. Each glyph is drawn once into the atlas as a distance field (distances to its edge), so text stays sharp at any size, turned or scaled, and is the same on the desktop and in a page. A `label` takes `on_click` (its box: as wide as `text_size` gives, from its top left corner), and so does a `paragraph` (its box: `width` wide and as tall as its lines). `text_caret(text, index, size, font)` is how far from the left of a line its place before a character is, for a caret.

Which fonts a system has differs, so characters outside the default font may be wider on one than on another; give `font` a file with all the characters an app needs when that matters. With `DESTRIER_SYSTEM_FONTS=0` in the environment, the system's fonts are left out: for tests that print a window's text and its widths. In a page and on Apple's systems, these characters are drawn by the browser or the system. Elsewhere, scripts whose letters change places (Hindi, Thai with some marks) are drawn in the order they are written.

In 3D, `label3d(text, at, size, color)` draws text whose box is centered on `at`, always facing the eye, `size` metres to the em; solids in front of it hide it, and it takes `on_click` like a solid. It takes `font`, `align`, `line_height` and `crisp` (see [Pixel art](#pixel-art)).

## 3D scenes

`scene3d(camera, light) { ... }` is an item of a 2D scene: its solids are drawn, with depth, over the items before it and under the items after it. Coordinates are metres, y going up.

| Function | Draws |
|---|---|
| `box(at, rotate, scale, width, height, depth, color, material, corner_radius)` | A box around its center, its edges round with a `corner_radius`. |
| `cube(at, rotate, size, color, material)` | A cube around its center. |
| `sphere(at, rotate, radius, color, material, sides)` | A sphere around its center, smoothly lit. |
| `plane(at, rotate, width, depth, color, material)` | A flat rectangle in x and z, facing up: a floor. |
| `cylinder(at, rotate, radius, height, top_radius, color, material, sides)` | A cylinder standing along y; with a `top_radius`, narrower or wider at its top. |
| `cone(at, rotate, radius, height, color, material, sides)` | A cone, its point up. |
| `torus(at, rotate, radius, tube, color, material, sides)` | A ring lying flat, `tube` the radius of its tube. |
| `capsule(at, rotate, radius, height, color, material, sides)` | A cylinder with round ends, `height` tall with them. |
| `ring(at, rotate, inner_radius, radius, color, material, sides)` | A flat ring facing up, or a disc when `inner_radius` is 0.0. |
| `tube(points, at, rotate, radius, closed, color, material, sides)` | A tube along a smooth curve through `points`: a wire, a rail. |
| `tetrahedron`, `octahedron`, `dodecahedron`, `icosahedron` `(at, rotate, radius, color, material)` | Solids of 4, 8, 12 and 20 equal faces, their corners `radius` from the center. |
| `model(file, at, rotate, scale, color)` | A glTF model (see [Models](#models)). |
| `mesh(points, triangles, at, rotate, scale, color, material)` | Triangles through `points` (`Vector`s): `triangles` holds three indices into them for each, counterclockwise as seen from outside. Each triangle is lit flat, unless `smooth = true` or `normals` are given (see [Meshes](#meshes)). |
| `instances(solid, poses, colors)` | `solid` once at each of `poses` (see [Many solids](#many-solids)). |
| `line3d(points, color, width, closed, glow)` | A line `width` pixels wide however far it is, that takes no light. |
| `sprite3d(image, at, width, height, turn, color, smooth, glow)` | An image always facing the eye, `width` by `height` metres: a halo, smoke, a tree far away. |
| `sun(direction, color, intensity)` | Another light from far away, shining along `direction`. |
| `lamp(at, color, intensity, range)` | A light at a point, shining every way and fading to nothing `range` metres away. |
| `spot(at, direction, color, intensity, range, angle, softness)` | A lamp shining only along `direction`, in a cone of `angle` degrees, its edge fading over a `softness` share of it. |
| `label3d(text, at, size, color)` | Text facing the eye, centered on `at` (see [Text](#text)). |
| `group3d(at, rotate, scale) { ... }` | Its solids, scaled, turned and moved as one; lamps in it move with it. |

`sides` is how many flat sides stand for a round one (3 to 512). Left out, the module picks it from how large the solid shows: 48 around a round solid and 16 around a `tube` for one near the eye, fewer for a small or far one, where the difference would be less than a pixel. A number you give is always kept: 6 for a pencil, 200 for a planet that fills the screen.

`rotate` is a `Vector` of radians around x, then y, then z. `Camera(eye, target, up, field_of_view, near, far)` looks from `eye` at `target` (default: from (0, 1.5, 5) at the origin, a 50 degree field of view). `Light(direction, ambient, color, intensity)` is the scene's main sun, and `ambient` the share of light every side gets; up to 8 lights count in a scene, this sun among them. With a `ground` color, the ambient light comes from above in the light's color and from below in the ground's, as outdoors. With `shadows = true`, the solids cast [shadows](#shadows-in-3d) from this sun.

`Material(specular, shininess, emissive, texture)` is how a surface takes light: `specular` is how bright its highlights are (0.2 by default, 0.0 for none) and `shininess` how small (32 by default; higher is smaller and sharper); an `emissive` solid shows its color whatever the light (a lamp's bulb); `texture` is an image wrapped onto it (each side of a box, around a sphere, across a plane), its colors multiplied by the solid's `color`. Light is computed for each pixel on the GPU (Blinn-Phong).

`Material(normal_map = asset("images/bricks_normal.png"))` gives a flat surface small slopes for the light to fall on: a normal map is the bluish image that 3D programs save beside a texture, with green for the slopes that face up (as OpenGL and glTF have it). It is wrapped as `texture` is, and the two can be used together; the shape itself stays as it is, so its outline is still smooth. A model's own normal maps are drawn too.

A material may also say:

- **`roughness`** (0.0 for a mirror's surface, 1.0 for chalk) and **`metalness`** (1.0 for a metal): with either, the surface takes light by them instead of `specular` and `shininess`, as other 3D tools do. They look best with `tone = Tone.Filmic` (see [Fog and tone](#fog-and-tone)).
- **`double_sided = true`**: seen from behind too, as a flag or a road made with `mesh`.
- **`glow = true`**: its color is added to what is behind it, as light is: a halo, a flame, a tracer. It hides nothing.
- **`casts_shadow = false`**: casts no shadow.

A solid with a see-through `color` (or image) shows what is behind it, wherever each is in the list: see-through solids are drawn after the others, the farthest first (by their centers), and hide nothing behind them.

```destrier check
from graphics import Scene, Vector, Color, Camera, Material, scene, scene3d, plane, box, sphere, lamp, asset

enum Msg {
    Tick
}

fun draw(angle: Float) -> Scene<Msg> {
    scene {
        scene3d(camera = Camera(eye = Vector(0.0, 2.0, 5.0))) {
            plane(width = 8.0, depth = 8.0, color = Color.hex("#3a4a3f"))
            box(at = Vector(-1.0, 0.5, 0.0), rotate = Vector(0.0, angle, 0.0), material = Material(texture = asset("images/checker.png")))
            sphere(at = Vector(1.0, 0.6, 0.0), radius = 0.6, color = Color.hex("#d94f70"), material = Material(specular = 0.8, shininess = 64.0))
            lamp(at = Vector(0.0, 2.0, 1.5), color = Color.hex("#9fc3ff"), range = 6.0)
        }
    }
}
```

Solids take `on_click` too (see [Clicks](#clicks)).

### Shadows in 3D

`Light(shadows = true)` makes the solids cast shadows from the scene's main light, on each other and on themselves. They fall within `shadow_size` metres around the camera's target (20.0 by default: 10 on each side): the smaller it is, the sharper they are. The other lights cast none. See-through and glowing solids, sprites, lines and labels cast none either.

### Fog and tone

`scene3d(fog = Fog(color, near, far))` fades the scene to `color` with distance, from `near` metres from the eye to `far`. Give the scene's `background` the same color, so that far solids disappear into it.

`scene3d(tone = Tone.Filmic, exposure = 1.0)` adds light up as real light does, then bends it as film does (ACES), so that bright places keep their color instead of turning white; `exposure` makes the whole brighter or darker. The default, `Tone.Plain`, adds the colors up as they are.

```destrier check
from graphics import Camera, Color, Fog, Light, Material, Scene, Tone, Vector, scene, scene3d
from graphics import capsule, cylinder, plane, spot, torus

enum Msg {
    Tick
}

fun draw(angle: Float) -> Scene<Msg> {
    sky = Color.hex("#cfe3f5")
    gold = Material(metalness = 1.0, roughness = 0.3)
    light = Light(shadows = true, shadow_size = 12.0, ground = Color.hex("#6b5a3c"), intensity = 1.5)
    scene(background = sky) {
        scene3d(Camera(eye = Vector(0.0, 3.0, 6.0)), light, fog = Fog(sky, 10.0, 40.0), tone = Tone.Filmic) {
            plane(width = 80.0, depth = 80.0, color = Color.hex("#7c9a5e"), material = Material(roughness = 1.0))
            cylinder(at = Vector(-1.5, 0.5, 0.0), color = Color.hex("#d94f70"))
            torus(at = Vector(0.0, 0.7, 0.0), rotate = Vector(1.57, 0.0, angle), color = Color.hex("#ffd34d"), material = gold)
            capsule(at = Vector(1.5, 0.5, 0.0), color = Color.hex("#4f7cd9"))
            spot(at = Vector(0.0, 4.0, 2.0), angle = 40.0, range = 8.0)
        }
    }
}
```

### Meshes

`mesh(points, triangles)` lights each triangle flat. For a round solid, `smooth = true` lights each point by the average of the triangles that share it (the same index in `triangles`), and `normals` gives each point's own direction instead. `places` is where each point is on the material's texture, from `Point(0.0, 0.0)`, its top left, to `Point(1.0, 1.0)`: a road's surface, a flag's picture.

### Many solids

A thousand solids moving at once are fine. The shape of a solid (its triangles) is kept on the GPU from the second frame that shows it. After that, a solid that moves, turns or changes color costs a few numbers a frame, however many triangles it has, and so does a moving camera.

`instances(solid, poses, colors)` says it in one line, and spares your program from making each solid: `solid` (or a whole `group3d`) is drawn once at each `Pose(at, rotate, scale)`, its color multiplied by the one of `colors` at the same place, if given. A click on any of them is a click on `solid`.

What a frame takes of the page's main thread, the median in headless Chromium with WebGL2 on a cloud machine with 4 cores, at 800 by 600 (no phone was measured):

| Scene, moving | Time |
|---|---|
| 1,000 turning cubes | 2.1 ms |
| A board of 64 balls, the camera turning | 0.5 ms |
| 8 runners, 60 platforms, 560 particles | 1.5 ms |
| A race: scenery, 3 karts, 560 particles, shadows | 2.3 ms |

What still costs more:

- **Triangles are still drawn**, by the GPU, and once more for shadows while something that casts them moves. Solids behind the eye or out of its view are left out, and small ones have fewer sides. A `sides` you give is kept: leave it out unless you want the flat sides to show.
- **A shape that changes each frame** (a `mesh` with new points, a `tube` along a moving curve) is computed and sent again each time. Move a solid with `at`, `rotate`, `scale` or a `group3d`, not by changing its points.
- **A `mesh`** is read point by point from the scene each frame, even when it stays the same: a `sphere` costs less than the same shape as a `mesh`.
- **A [model](#models) that moves its own parts** (`animation`): the processor works out where its joints are, and the GPU moves its points. One whose shape changes too (morph targets) is computed on the processor.

```destrier check
from graphics import Color, Pose, Scene, Vector, cone, instances, scene, scene3d

enum Msg {
    Tick
}

fun forest(seconds: Float) -> Scene<Msg> {
    fun tree(index: Int) -> Pose {
        n = index.to_float()
        Pose(at = Vector(n.sine() * 10.0, 0.5, n.cosine() * n / 20.0), rotate = Vector(0.0, 0.0, seconds.sine() * 0.05))
    }
    scene {
        scene3d {
            instances(cone(color = Color.hex("#2f6b3a")), (0..200).to_list().map(tree))
        }
    }
}
```

### What a frame costs

`App(..., frame_times = true)` shows in the corner how many frames a second the app draws, and the milliseconds its program takes for one:

- **Few frames and few milliseconds:** the GPU is the slow part. Fewer pixels help (`max_pixel_ratio = 2.0` on phones, fewer large see-through shapes one over another), and so do fewer lamps and no shadows.
- **Many milliseconds:** the program is. Look for lists made again each frame that could be kept in the state, for a `mesh` of many points, and for shapes that change each frame.
- **An app that stands still** draws nothing: a frame that would be the same as the one shown is not drawn, with `on_frame` too.

### Models

`model(asset("models/ship.glb"))` draws a glTF 2.0 model: a binary `.glb` file, or a `.gltf` file whose buffers and images are inside it as `data:` URIs (a `.gltf` with files beside it cannot be read: export it as `.glb`). It draws the model's default scene, each node at its place, each mesh's triangles with its normals (lit flat where it has none), its material's base color and base color image, and how smooth and metallic it is, approached with specular and shininess; double-sided materials are drawn from both sides, and unlit ones (`KHR_materials_unlit`) as emissive. `color` multiplies its colors. Its normal maps, skins and morph targets are drawn too. Not drawn yet: cameras and lights from the file, textures that repeat (their places beyond the image are held at its edge), and the other PBR maps (occlusion, emissive). A file that cannot be read draws nothing and says why on standard error, once.

```destrier
from graphics import Scene, Vector, Camera, Color, scene, scene3d, plane, model, asset, scene_text

enum Msg {
    Picked
}

fun draw(angle: Float) -> Scene<Msg> {
    scene {
        scene3d(camera = Camera(eye = Vector(3.0, 2.0, 4.0))) {
            plane(width = 6.0, depth = 6.0, color = Color.hex("#3a4a3f"))
            model(asset("models/toys.glb"), rotate = Vector(0.0, angle, 0.0), on_click = Msg.Picked)
        }
    }
}

print(scene_text(draw(0.5)))
```

```text output
scene #000000
  scene3d eye 3,2,4 target 0,0,0 light -0.4,-1,-0.6 #ffffff 0.7 ambient 0.3
    plane at 0,0,0 6x6 color #3a4a3f
    model 2144 bytes at 0,0,0 rotate 0,0.5,0 clickable

```

A model is read once, the first time it is drawn, and kept; its images go into the atlas like other images.

A model with animations stands as its file has it until it is given `seconds`: how long it has been in its animation. An app counts them in its state, from its frames, so a model is where the state says, in a test as in a window. `animation` is the animation's name (the file's first one without it), and `loops = false` stops it at its end instead of starting it again. `model_animations(file)` lists a file's animations, each with its `name` and how many `seconds` it takes.

```destrier check
from graphics import App, Scene, Step, asset, model, scene, scene3d

enum Msg {
    Frame { seconds: Float }
    Jumped
}

class Fox {
    seconds: Float = 0.0
    // When it last jumped.
    jumped: Float? = none
}

fun draw(fox: Fox) -> Scene<Msg> {
    file = asset("models/toys.glb")
    jumped = fox.jumped
    scene {
        scene3d {
            jumped? {
                model(file, animation = "jump", seconds = fox.seconds - jumped, loops = false)
            } else {
                model(file, animation = "walk", seconds = fox.seconds, on_click = Msg.Jumped)
            }
        }
    }
}

fun update(fox: Fox, msg: Msg) -> Step<Fox, Msg> {
    match msg {
        Msg.Frame { seconds } => Step(Fox(fox.seconds + seconds, fox.jumped))
        Msg.Jumped => Step(Fox(fox.seconds, fox.seconds))
    }
}

app = App(Fox(), draw, update, on_frame = Msg.Frame)
```

A moving model is computed again for each moment it is drawn at, on the processor: some tens of characters of a few thousand triangles each are fine, a crowd is not.

## Drawings among widgets

The [ui](ui.md) module's `drawing(scene, width, height)` shows a scene among an app's widgets: it is a widget like `column` or `button`, so an app can put a board, a chart or a 3D view among its text and inputs, in a page or in a window. The scene's `on_click` messages go to the app's `update`, found in the scene's own pixels, 2D items and 3D solids alike. `width` and `height` are the drawing's size in pixels (default 300 by 150).

```destrier
from ui import Step, Ui, App, drawing, paragraph, column
from graphics import Scene, Color, scene, rectangle

enum Msg {
    Pick { name: String }
}

fun palette() -> Scene<Msg> {
    scene {
        rectangle(
            x = 10.0,
            y = 10.0,
            width = 60.0,
            height = 60.0,
            fill = Color.hex("#c0392b"),
            on_click = Msg.Pick("red"),
        )
        rectangle(
            x = 80.0,
            y = 10.0,
            width = 60.0,
            height = 60.0,
            fill = Color.hex("#27ae60"),
            on_click = Msg.Pick("green"),
        )
    }
}

fun view(picked: String) -> Ui<Msg> {
    column {
        drawing(palette(), width = 150.0, height = 80.0)
        paragraph("Picked: {picked}")
    }
}

fun update(picked: String, message: Msg) -> Step<String, Msg> {
    match message {
        Msg.Pick { name } => Step(name)
    }
}

page = App("nothing", view, update)
print(page.test().click_drawing(100.0, 40.0).ui_text())
```

```text output
column
  drawing 150.0x80.0
  paragraph "Picked: green"
```

In a page, the scene is drawn again each time the view changes, with WebGPU or WebGL2 like a graphics app; an app may hold several drawings. The scene is a plain value of the view, so it changes with the state, as the rest of the app does. When only the drawing changed, the page draws its canvas again and leaves the rest as it is.

A drawing hears what a graphics app hears, with the same names and meanings: `on_frame`, `on_key_down`, `on_key_up`, `on_pointer_down`, `on_pointer_up`, `on_pointer_move`, `on_pointer`, `on_wheel` and `on_wheel_at`, with points in the scene's own pixels. So a page holds a game, or a pad to draw on, beside its text and inputs:

```destrier
from ui import App, Ui, Step, column, text_field, drawing
from graphics import Key, Point, Pointer, PointerChange, Vector, scene, line, scene3d, box

class State {
    name: String = ""
    stroke: List<Point> = []
    right: Bool = false
    x: Float = 0.0
}

enum Msg {
    Named { name: String }
    Pen { pointer: Pointer }
    Down { key: Key }
    Up { key: Key }
    Frame { seconds: Float }
}

fun view(state: State) -> Ui<Msg> {
    column {
        text_field(state.name, label = "Name", on_change = Msg.Named)
        drawing(scene { line(state.stroke, width = 3.0) }, id = "pad", on_pointer = Msg.Pen)
        drawing(scene { scene3d { box(at = Vector(state.x, 0.0, 0.0)) } }, id = "cube", on_frame = Msg.Frame, on_key_down = Msg.Down, on_key_up = Msg.Up)
    }
}

fun update(state: State, message: Msg) -> Step<State, Msg> {
    match message {
        Msg.Named { name } => Step(state.with(name = name))
        Msg.Pen { pointer } => match pointer.change {
            PointerChange.Down => Step(state.with(stroke = [pointer.at]))
            _ => Step(state.with(stroke = state.stroke.append(pointer.at)))
        }
        Msg.Down { key } => Step(state.with(right = key == Key.Right))
        Msg.Up { key } => Step(state.with(right = false))
        Msg.Frame { seconds } => Step(if state.right { state.with(x = state.x + seconds) } else { state })
    }
}

app = App(State(), view, update).test()
drawn = app.pointer(Pointer(1, Point(10.0, 10.0), PointerChange.Down)).pointer(Pointer(1, Point(40.0, 30.0)))
print(drawn.state.stroke.length())
print(app.key_down(Key.Right).frame(0.5).key_up(Key.Right).frame(0.5).state.x)
```

```text output
2
0.5
```

- A press keeps its pointer: a drag goes on outside the drawing until it is let go.
- A drawing with key events takes the focus, by a click or Tab, and hears the keys while it has it. While nothing in the app has the focus, the first drawing with key events hears them. A key held when the focus goes elsewhere is let go: `on_key_up` is sent.
- Frames come only while the drawing is in sight and its window or tab is shown.
- A drawing with `on_wheel` or `on_wheel_at` (to zoom a board, say) keeps the wheel: the page, or the list it is in, does not scroll under it. Over any other drawing they scroll as usual.
- The colors of `ui`'s [`theme()`](ui.md#themes) are those of the theme in use.

`click_drawing(x, y)` on an `AppTest` clicks the app's first drawing at a point of its scene. `examples/seat_picker.dst` picks seats in a drawing and lists them beside it.

## Testing an app

`app.test()` runs the app without a window. Send it messages, events and frames, and look at its state and scene:

```destrier
from graphics import App, Scene, Step, Key, Color, scene, rectangle

enum Msg {
    Clicked
    Pressed { key: Key }
    Frame { seconds: Float }
}

class Game {
    clicks: Int = 0
    x: Float = 0.0
}

fun draw(game: Game) -> Scene<Msg> {
    scene {
        rectangle(x = game.x, y = 0.0, width = 50.0, height = 50.0, on_click = Msg.Clicked)
    }
}

fun update(game: Game, message: Msg) -> Step<Game, Msg> {
    match message {
        Msg.Clicked => Step(game.with(clicks = game.clicks + 1))
        Msg.Pressed { key } => match key {
            Key.Right => Step(game.with(x = game.x + 10.0))
            _ => Step(game)
        }
        Msg.Frame { seconds } => Step(game)
    }
}

app = App(Game(), draw, update, on_key_down = Msg.Pressed, on_frame = Msg.Frame)
moved = app.test().key_down(Key.Right).key_down(Key.Right)
print(moved.state.x)
print(moved.click(10.0, 25.0).state.clicks)
print(moved.click(45.0, 25.0).state.clicks)
print(app.test().frames(60).send(Msg.Clicked).state.clicks)
```

```text output
20.0
0
1
1
```

`app.test(storage = ..., now = ..., safe_area = Insets(top = 47.0), notifications = true)` starts the test as the app starts, its `run` commands done and `on_show` sent, with `storage` (a `Map<String, String>`) as what `save` kept before and its clock at `now` (an `Instant`); the test keeps storage in memory, in its `storage` field, and the clipboard in its `clipboard` field. `clock(now)` sets the time `clock` gives, and `hide()` and `show()` send `on_hide` and `on_show`, so that a test checks time away without waiting, `back()` sends `on_back`, and `leave_fullscreen()` and `leave_pointer_lock()` do what Escape does (the fields `fullscreen` and `pointer_locked` say how it is), `prefer(preferences)` changes what `preferences` gives, and `drop(files, x, y)` sends `on_drop` (files made with `PickedFile(name, bytes)`). `gamepad(news)` sends `on_gamepad` (`app.gamepad(Gamepad.Pressed(0, PadButton.South))`). `notifications` is what `notifications_allowed` and `ask_notifications` answer (`false` by default), and `scheduled` holds the notifications `notify_at` asked for and not cancelled, by id (each a `Notification`: `id`, `at`, `title`, `body`). `wait(milliseconds)` moves the test's time on: the timers of `after` and `every` due by then send their messages in the order they come, and its clock moves on as much. `send(message)`, `frames(count, seconds = 1/60)`, `key_down(key)`, `key_up(key)`, `press(key_press)` (`on_key`), `type_text(text)` (`on_text`), `click(x, y)`, `tap(x, y)` (down, then up), `hover(x, y)`, `hold(x, y)` (a long press), `pointer_move(x, y)`, `pointer_up(x, y)`, `pointer(pointer)` (`on_pointer`, and the events above it brings), `wheel(x, y, dx, dy)` and `resize(width, height, safe = Insets())` each give the test after it; `state` is the state, `scene()` the scene `draw` gives, `scene_text()` that scene as text, and `draw_list()` the numbers the GPU is sent (see below).

`scene_text` (also a function: `scene_text(scene)`) writes one item a line, a group's items indented under it, colors in hex, numbers without trailing zeros and images by their size, so that a test can compare a whole scene at once:

```destrier
from graphics import Scene, Color, Point, scene, group, rectangle, circle, line, scene_text

enum Msg {
    Clicked
}

fun draw(score: Int) -> Scene<Msg> {
    scene(background = Color.hex("#102030")) {
        rectangle(x = 10.0, y = 10.0, width = score.to_float() * 2.0, height = 8.0, fill = Color.hex("#7fd18b"))
        group(x = 100.0, y = 50.0, rotate = 0.5) {
            circle(radius = 12.0, stroke = Color.hex("#ffffff"), stroke_width = 2.0, on_click = Msg.Clicked)
        }
        line([Point(0.0, 100.0), Point(200.0, 100.0)], width = 2.0)
    }
}

print(scene_text(draw(30)))
```

```text output
scene #102030
  rectangle 10,10 60x8 fill #7fd18b
  group at 100,50 rotate 0.5
    circle 0,0 radius 12 fill #ffffff stroke #ffffff 2 clickable
  line 0,100 200,100 width 2 color #ffffff

```

## Running apps

On the desktop, apps need two libraries at run time, loaded when the app starts (so programs that do not draw need nothing):

- **SDL3** (`libSDL3`), for the window, keys and pointer: `brew install sdl3` on macOS; on Linux, your distribution's `libsdl3` package where it has one, or SDL's release built from source.
- **wgpu-native** (`libwgpu_native`), for the GPU: `brew install wgpu-native` on macOS; elsewhere, download the release for your platform from [its releases](https://github.com/gfx-rs/wgpu-native/releases) and put `libwgpu_native.so` next to your program, or in a folder named by `DESTRIER_GRAPHICS_LIBRARIES`.

`DESTRIER_GRAPHICS_LIBRARIES` is a list of folders separated by `:` where the libraries are looked for first; then the program's own folder, then the system's (on macOS, Homebrew's before it). wgpu-native draws with Vulkan on Linux and Metal on macOS. A Linux machine without a GPU can draw with Mesa's software Vulkan (`apt install mesa-vulkan-drivers`).

In a browser, apps draw with WebGPU, which current versions of Chrome, Edge, Safari and Firefox have (on some systems, not yet on Linux, or behind a setting). A browser without it draws the app with WebGL2 instead, which every current browser has: the same triangles, lights, images and clicks, so the picture is the same and the program does not change (it cannot tell which one draws). A browser with neither shows a message in the page.

Two variables draw without a window, for tests and screenshots: `DESTRIER_GRAPHICS_CAPTURE=shot.png` draws off screen (no SDL3 needed) and writes the last frame to a PNG, after `DESTRIER_GRAPHICS_FRAMES` frames (default 1) of 1/60 second each.

## Shipping apps

`dst bundle app.dst` builds an app ready to hand to people, for the system it runs on. The app's images, models, fonts and sounds are in the program already (`asset`); the bundle adds the libraries it loads, SDL3, wgpu-native and the screen readers' `libdestrier_access` (only those it uses: a program that only plays sounds takes SDL3 alone), taken from the folders of `DESTRIER_GRAPHICS_LIBRARIES`, then from `dst`'s own folder, then from where the system keeps them. A library not found is left out with a warning, and the app then needs it installed where it runs.

```text
dst bundle --name "Spinning Cube" --icon icon.png --id org.example.cube --version 1.2.0 spinning_cube.dst
```

| Option | Meaning |
| --- | --- |
| `--name` | The app's name, as people see it. Default: the file's name in words (`spinning_cube.dst` gives `Spinning Cube`). |
| `--icon` | A square PNG of 16, 32, 64, 128, 256, 512 or 1024 pixels (1024 is best: the system scales it down). |
| `--id` | The bundle identifier on macOS (`org.example.cube`). Default: `org.destrier.` and the file's name. |
| `--version` | The version macOS and Windows show. Default `1.0.0`. |
| `--target windows` | On Linux or macOS, a Windows app (with MinGW-w64 installed). |
| `--target android` | An Android app (`.apk`, and with `--aab` an App Bundle for Google Play): see [Phones](../tools/phones.md). |

With an `[update]` section in `destrier.toml`, the app can [update itself](updates.md).

On **macOS** it writes `Spinning Cube.app`: the program in `Contents/MacOS`, the libraries in `Contents/Frameworks` (where the program looks for them), the icon as `.icns` in `Contents/Resources`, and an `Info.plist`. To hand it to people outside your own Mac, sign it with your Developer ID and have Apple notarize it (`codesign --deep --options runtime`, then `xcrun notarytool submit` and `xcrun stapler staple`); without that, macOS asks them to open it from the Finder's menu the first time.

On **Linux** it writes the folder `spinning_cube-linux/`: the program with the libraries beside it, the icon, a `spinning_cube.desktop` menu entry, and `install.sh`, which copies the folder to `~/.local/share/spinning_cube` and puts the app in the person's menu. Archive the folder (`tar czf spinning_cube-linux.tar.gz spinning_cube-linux`) to hand it out. The machine needs Vulkan drivers (Mesa's are in every distribution).

An app that plays video or sound (`video`, `audio`, `play_media` in its file) needs `ffmpeg` and `ffprobe`. Set `DESTRIER_FFMPEG` to a folder of builds of them that run alone (static builds, from ffmpeg.org's download page) and the bundle ships them beside the program; without it, `dst bundle` says the app needs them installed.

On **Windows** (or on Linux and macOS with `--target windows`, which cross-builds with MinGW-w64) it writes the folder `spinning_cube-windows/`: `spinning_cube.exe`, with the icon, name and version inside it (Explorer and the taskbar show them) and no console window, and `SDL3.dll`, `wgpu_native.dll` and `destrier_access.dll` beside it, where Windows looks first. Built elsewhere, the DLLs are taken from the folders of `DESTRIER_WINDOWS_LIBRARIES` (`SDL3-<version>-win32-x64.zip` from SDL's releases, `wgpu-windows-x86_64-msvc-release.zip` from wgpu-native's). Zip the folder to hand it out; `ffmpeg.exe` and `ffprobe.exe` come from `DESTRIER_FFMPEG` as above. The window draws with Direct3D 12 or Vulkan, which every Windows 10 and 11 machine has.

### Building bundles on GitHub Actions

A workflow that builds the app for macOS and Linux each time a version tag is pushed, and attaches the bundles to the release. It installs `dst` with the [install script](../getting-started/installing.md), and SDL3 and wgpu-native for the bundle to take:

```yaml
name: App release
on:
  push:
    tags: ["v*"]
permissions:
  contents: write
jobs:
  bundle:
    strategy:
      matrix:
        include:
          - runner: macos-latest
            wgpu: wgpu-macos-aarch64-release.zip
          - runner: ubuntu-latest
            wgpu: wgpu-linux-x86_64-release.zip
    runs-on: ${{ matrix.runner }}
    steps:
      - uses: actions/checkout@v4
      - name: Install dst
        run: |
          curl -fsSL https://raw.githubusercontent.com/MaxDude132/destrier/main/install.sh | sh
          echo "$HOME/.local/bin" >> "$GITHUB_PATH"
      - name: Install SDL3 and wgpu-native
        run: |
          curl -fsSL -o wgpu.zip "https://github.com/gfx-rs/wgpu-native/releases/download/v29.0.1.1/${{ matrix.wgpu }}"
          mkdir -p libs && unzip -j -o wgpu.zip 'lib/*' -d libs
          if [ "$RUNNER_OS" = macOS ]; then
            brew install sdl3 && cp "$(brew --prefix sdl3)"/lib/libSDL3.0.dylib libs/
          else
            sudo apt-get install -y cmake ninja-build libx11-dev libxext-dev libwayland-dev libxkbcommon-dev libpulse-dev
            curl -fsSL https://github.com/libsdl-org/SDL/releases/download/release-3.4.8/SDL3-3.4.8.tar.gz | tar xz
            cmake -S SDL3-3.4.8 -B sdl -G Ninja -DCMAKE_BUILD_TYPE=Release && cmake --build sdl
            cp sdl/libSDL3.so.0 libs/
          fi
      - name: Bundle
        env:
          DESTRIER_GRAPHICS_LIBRARIES: ${{ github.workspace }}/libs
        run: |
          dst bundle --icon icon.png --version "${GITHUB_REF_NAME#v}" game.dst
          if [ "$RUNNER_OS" = macOS ]; then
            ditto -c -k --keepParent Game.app game-macos.zip
          else
            tar czf game-linux.tar.gz game-linux
          fi
      - name: Attach to the release
        env:
          GH_TOKEN: ${{ github.token }}
        run: gh release upload "$GITHUB_REF_NAME" game-* --clobber || gh release create "$GITHUB_REF_NAME" game-*
```

## How it works

Each time the app changes, the module turns the scene into a **draw list**, a `List<Float>`: each item is a kind number followed by its values (a rectangle is `11`, its 2D transform, its fill color, its outline, then `x y width height corner_radius`; a 3D view starts with `2` and its camera and light, and ends with `3`), plus the images the items name. The runtime (`runtime/graphics.c`, the same C on the desktop and in WebAssembly) turns the list into triangles: 2D shapes in pixels to the GPU's coordinates (concave polygons cut into triangles, outlines and lines into strips), 3D solids through the camera with their normals and places in the world, models read with cgltf, images decoded (stb_image) into the atlas, text laid out and its glyphs drawn into the atlas as distance fields (stb_truetype). A solid's shape seen in two frames is kept on the GPU, its triangles sent once; from then on a frame only gives each copy's place, color and material, and the vertex shader puts its corners in the world. A click on a 3D scene computes all the triangles and tests those under the pointer. The triangles are drawn with the WebGPU API: in passes that each begin with a 3D scene (its shadow map first), solids before see-through ones: wgpu-native on the desktop, the browser's own `navigator.gpu` in a page, or WebGL2 when the page has no WebGPU (`destrier.js` reads the triangles, the lights and the atlas's changed rows straight from the program's memory). The same shader (in GLSL for WebGL2) lights 3D pixels and samples images everywhere. Pictures are smoothed with 4x multisampling.

`examples/gallery.dst` draws one of everything.

See [the design rationale](../rationale/graphics.md) for why apps are built this way.

`map_drawings(items, change)` gives a scene's drawings with their `on_click` messages passed through `change`, for a part of a program that draws with its own messages; `clicks_at(items, point, size)` gives the messages a click at `point` would send.
