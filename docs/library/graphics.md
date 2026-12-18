# Graphics: apps that draw

```destrier check
from graphics import App, Scene, Step, Key, Color, Point, Vector, Camera, scene, rectangle, cube
```

The `graphics` module writes apps that draw with the GPU: games, simulations, editors, visualizations. The same program opens a **window on the desktop** (`dst run`, `dst build`) or fills a **canvas in a page** (`dst build --target web`). Scenes mix **2D shapes and 3D solids** in one picture.

An app is built the way [pages](browser.md) are:

- a **state**, any value (usually a class);
- a **draw** function, pure, from the state to a **scene**: what the window shows;
- an **update** function, pure, from the state and a **message** to a `Step`: the next state and commands to run.

Frames, keys, clicks and resizes become messages. The runtime calls `update`, then `draw`, and the GPU draws the scene. Nothing in the program draws directly, and nothing waits.

> This is the first stage of the module: rectangles, circles, ellipses and convex polygons in 2D, boxes and spheres lit by one sun in 3D, keys, the pointer, clicks on 2D shapes, the window's title. Text, images, models, sound and clicks on 3D solids come in the next stages.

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

`spinning_cube-web/` holds `index.html`, the program's `.wasm` and `destrier.js`; serve the folder (`dst dev examples/spinning_cube.dst` serves it and rebuilds on save). The canvas fills the page.

## Apps

`App(state, draw, update, ...)` takes the first state, the two functions, and:

| Parameter | Meaning |
|---|---|
| `title` | The window's title (the page's in a browser). Default `"Destrier"`. |
| `width`, `height` | The window's size in logical pixels; default 800 by 600. In a page the canvas fills the page. |
| `on_frame` | `(Float) -> M`: a message each frame (about 60 a second), with the seconds since the last one. Without it, the app is drawn again only after an event, and an idle app uses no CPU. |
| `on_key_down`, `on_key_up` | `(Key) -> M`: a key pressed or released (repeats are left out). |
| `on_pointer_down`, `on_pointer_up`, `on_pointer_move` | `(Point) -> M`: the mouse or a finger, in logical pixels from the top left. |
| `on_resize` | `(Size) -> M`: the window or page changed size. |

`.start()` opens the window and runs the app until the window is closed or `update` gives `quit()`.

`update` gives a `Step(state, commands)`. The commands are:

- `title(text)`: sets the window's title (the page's in a browser);
- `quit()`: closes the window and ends the program (nothing in a page);
- `send(message)`: runs `update` again right away with `message`.

`Key` is an enum: `Left`, `Right`, `Up`, `Down`, `Space`, `Enter`, `Escape`, `Tab`, `Backspace`, `Shift`, `Control`, `Alt`, `Meta`, `Letter { letter }` (`"a"` to `"z"`, lowercase whatever the Shift key), `Digit { digit }`, and `Other { name }` for the rest (`"F1"`, `"Delete"`, ...). The same keys come in a window and in a page.

## 2D scenes

`scene(background = ...) { ... }` is what `draw` gives: a background color, then items drawn in order, each over the ones before. Coordinates are logical pixels, from the top left corner, y going down.

| Function | Draws |
|---|---|
| `rectangle(x, y, width, height, fill)` | A rectangle from its top left corner. |
| `circle(x, y, radius, fill)` | A circle around (`x`, `y`). |
| `ellipse(x, y, radius_x, radius_y, fill)` | An ellipse around (`x`, `y`). |
| `polygon(points, fill)` | A convex polygon through a list of `Point`s. |
| `group(x, y, rotate, scale) { ... }` | Its items, scaled, turned by `rotate` radians (clockwise) and moved by (`x`, `y`), as one. Groups nest. |

`Color(red, green, blue, alpha)` takes parts from 0.0 to 1.0 (sRGB; `alpha` 1.0 is opaque), and `Color.hex("#e6812f")` reads CSS notation (`#rgb`, `#rrggbb`, `#rrggbbaa`). Shapes with an alpha below 1.0 blend over what is under them.

### Clicks

Each 2D shape takes `on_click = message`. A click (pointer down) goes to the **topmost** shape under the pointer that has an `on_click`, whatever its group's place, then to `on_pointer_down` if the app has one. Shapes without `on_click` let clicks through.

## 3D scenes

`scene3d(camera, light) { ... }` is an item of a 2D scene: its solids are drawn, with depth, over the items before it and under the items after it. Coordinates are metres, y going up.

| Function | Draws |
|---|---|
| `box(at, rotate, scale, width, height, depth, color)` | A box around its center. |
| `cube(at, rotate, size, color)` | A cube around its center. |
| `sphere(at, rotate, radius, color)` | A sphere around its center. |
| `group3d(at, rotate, scale) { ... }` | Its solids, scaled, turned and moved as one. |

`rotate` is a `Vector` of radians around x, then y, then z. `Camera(eye, target, up, field_of_view, near, far)` looks from `eye` at `target` (default: from (0, 1.5, 5) at the origin, a 50 degree field of view). `Light(direction, ambient)` is a sun shining along `direction`, and `ambient` the share of light every side gets. Solids take `on_click` too; it is kept for the stage that brings clicks on 3D solids, and does nothing yet.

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

`send(message)`, `frames(count, seconds = 1/60)`, `key_down(key)`, `key_up(key)`, `click(x, y)` and `pointer_move(x, y)` each give the test after it; `state` is the state, `scene()` the scene `draw` gives, and `draw_list()` the numbers the GPU is sent (see below).

## Running apps

On the desktop, apps need two libraries at run time, loaded when the app starts (so programs that do not draw need nothing):

- **SDL3** (`libSDL3`), for the window, keys and pointer: `brew install sdl3` on macOS; on Linux, your distribution's `libsdl3` package where it has one, or SDL's release built from source.
- **wgpu-native** (`libwgpu_native`), for the GPU: download the release for your platform from [its releases](https://github.com/gfx-rs/wgpu-native/releases) and put `libwgpu_native.so` (`.dylib` on macOS) next to your program, or in a folder named by `DESTRIER_GRAPHICS_LIBRARIES`.

`DESTRIER_GRAPHICS_LIBRARIES` is a list of folders separated by `:` where the libraries are looked for first; then the program's own folder, then the system's. wgpu-native draws with Vulkan on Linux and Metal on macOS. A Linux machine without a GPU can draw with Mesa's software Vulkan (`apt install mesa-vulkan-drivers`).

In a browser, apps draw with WebGPU, which current versions of Chrome, Edge, Safari and Firefox have (on some systems, not yet on Linux, or behind a setting). A browser without it shows a message in the page instead; drawing with WebGL2 there comes in a later stage.

Two variables draw without a window, for tests and screenshots: `DESTRIER_GRAPHICS_CAPTURE=shot.png` draws off screen (no SDL3 needed) and writes the last frame to a PNG, after `DESTRIER_GRAPHICS_FRAMES` frames (default 1) of 1/60 second each.

## How it works

Each time the app changes, the module turns the scene into a **draw list**, a `List<Float>`: each item is a kind number followed by its values (a rectangle is `11`, its 2D transform, its color, then `x y width height`; a 3D view starts with `2` and its camera and light, and ends with `3`). The runtime (`runtime/graphics.c`, the same C on the desktop and in WebAssembly) turns the list into triangles: 2D shapes in pixels to the GPU's coordinates, 3D solids through the camera, lit by the sun, one color per side. The triangles are drawn with the WebGPU API: wgpu-native on the desktop, the browser's own `navigator.gpu` in a page (`destrier.js` reads the triangles straight from the program's memory). Pictures are smoothed with 4x multisampling.

See [the design rationale](../rationale/graphics.md) for why apps are built this way.
