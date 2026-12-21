# Images

`from images import fit, cover, resize, image_info, ImageInfo, ImageError`

The `images` module makes pictures smaller (or larger): thumbnails of uploads, photos cut down before they are stored. It reads and writes PNG and JPEG images, as `Bytes`, in servers, command-line programs and apps; pages in the browser cannot use it.

| Function | Gives | |
| --- | --- | --- |
| `fit(image, width, height, kind, quality)` | `Bytes ! ImageError` | The image inside `width` × `height`, its proportions kept; never made larger |
| `cover(image, width, height, kind, quality)` | `Bytes ! ImageError` | Exactly `width` × `height`, its proportions kept: what sticks out is cut off, the middle kept (square thumbnails) |
| `resize(image, width, height, kind, quality)` | `Bytes ! ImageError` | Exactly `width` × `height`, stretched |
| `image_info(image)` | `ImageInfo ! ImageError` | `width`, `height` and `kind` (`"png"` or `"jpeg"`) |

`kind` is the kind written, `"png"` or `"jpeg"`; left out, the image's own. `quality`, from 1 to 100 (85 if left out), is a JPEG's: lower is smaller and blurrier. A JPEG has no transparency, so transparent parts become white.

A photo from a phone is often stored sideways with a note (its EXIF orientation) saying how to turn it: the sizes `image_info` gives and the pictures made are upright. Shrinking averages all the pixels each new one covers, so thumbnails stay smooth instead of grainy.

An `ImageError` has a `message`: bytes that are not a PNG or JPEG image (GIF, WebP and AVIF cannot be read), damaged data, a size of 0 or over 16384 pixels, or an image of more than 8192 × 8192 pixels to read. Its `status()` is 422, so a server handler may pass it on.

```destrier check
from images import fit, cover, image_info
from files import read_bytes, write_file

image = read_bytes("photo.jpg")!
info = image_info(image)!
print("{info.width} × {info.height} {info.kind}")
write_file("small.jpg", fit(image, 800, 800, quality = 80)!)!
write_file("square.png", cover(image, 200, 200, kind = "png")!)!
```

In a server, an uploaded [`Image`](server.md#images) is a file: `cover(read_bytes(form.photo.path)!, 200, 200)!`.
