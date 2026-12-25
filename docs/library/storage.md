# Buckets

`from storage import Bucket, Folder, StoredFile, StorageError`

The `storage` module keeps files in an S3-compatible bucket: AWS S3, Cloudflare R2, Railway buckets, MinIO, Backblaze B2 and the like. A server keeps its uploads there with its `media` setting (see [Files in a bucket](server.md#files-in-a-bucket)); a program can also use a bucket directly.

## A bucket

A `Bucket` holds what such services give:

| Field | Default | What it is |
| --- | --- | --- |
| `endpoint` | | The service's address with its scheme: `"https://t3.storageapi.dev"` (Railway), `"https://<account>.r2.cloudflarestorage.com"`, `"https://s3.eu-west-3.amazonaws.com"`, `"http://127.0.0.1:9000"` (MinIO) |
| `name` | | The bucket's name |
| `access_key_id`, `secret_access_key` | | The keys requests are signed with |
| `region` | `"auto"` | The region requests are signed for: `"auto"` suits R2 and Railway, AWS wants the bucket's own |
| `path_style` | `false` | `true` puts the bucket in the path (`<endpoint>/<name>/<key>`), as MinIO and older buckets want; otherwise it goes in the host name (`<name>.<host>/<key>`) |
| `public_url` | `""` | Where anyone can read a public bucket's files, when it has such an address: `"https://photos.example.com"` |
| `media_links` | `none` | For a private bucket, how long the signed links last that a server's `/media/` sends browsers to |
| `cache_control` | `""` | The `cache-control` files are stored with, unless `put` gives another |
| `folder` | `""` | A folder inside the bucket put before every key: with `"site"`, the key `photos/a.png` is stored as `site/photos/a.png` |

`Bucket.from_environment(prefix = "")` reads them from environment variables named as Railway names its bucket's variables: `ENDPOINT`, `BUCKET`, `ACCESS_KEY_ID`, `SECRET_ACCESS_KEY` and `REGION`, each after `prefix` (`prefix = "S3_"` reads `S3_ENDPOINT`...). `BUCKET_PATH_STYLE=true`, `BUCKET_FOLDER` and `BUCKET_PUBLIC_URL` set the fields of those names. It gives `none` when `ENDPOINT` is not set, so that a program can fall back to something else on a laptop, and panics naming the missing variable when `ENDPOINT` is set and another one is not.

Printing a bucket shows its name and endpoint, never its secret key.

## A server's media

A server's `media` setting is a `storage.Media`: any value with the methods `local_folder()` (the folder on the server's disk served at `/media/`, `""` for none) and `as_bucket()` (the bucket, or `none`). Two classes have them:

- `Folder(path)`: a folder on the server's disk, relative to the folder the server runs in. `Folder("media")` is the default; `Folder("")` keeps no files.
- `Bucket(...)`: the files go to the bucket, and the server answers `/media/` from it, or sends browsers to the bucket's own address when it has a `public_url` or `media_links` (see [Files in a bucket](server.md#files-in-a-bucket)).

`media_url(media, path)` gives the address to show a stored file at, wherever it is: the bucket's own when it is public, else `/media/<path>`.

`media = Bucket.from_environment() ?? Folder("media")` uses the bucket where its variables are set and the folder elsewhere. Before spec item 135, `media` was a folder's path as a `String`: `dst fix` rewrites `media = "uploads"` as `media = Folder("uploads")` and adds the import.

## Reading and writing

| Method | Gives | What it does |
| --- | --- | --- |
| `put(key, body, content_type = "application/octet-stream", cache_control = none)` | `() ! StorageError` | Stores `body`, text or bytes, under `key`, replacing what was there; `cache_control` is how long browsers may keep it when they read it from the bucket |
| `get(key)` | `StoredFile ! StorageError` | The file under `key`: its `body` (`Bytes`; `text()` reads it as text), `content_type` and `etag` |
| `get_if_changed(key, etag)` | `StoredFile? ! StorageError` | The same, or `none` when the file's tag is still `etag` (for answering 304) |
| `delete(key)` | `() ! StorageError` | Removes the file; removing a key that holds nothing is not a failure |
| `public_address(key)` | `String?` | The file's address under the bucket's `public_url`, `none` without one |
| `signed_url(key, expires_in = 15 minutes)` | `String` | A URL anyone can open to read the file until it expires (7 days at most), without the keys: a presigned URL |

A `StorageError` has the `key`, the bucket's `status` (`404` when there is no such file, `403` when the keys are refused; `none` when no answer came) and a `message`.

```destrier check
from storage import Bucket
from time import Duration

bucket = Bucket.from_environment() ?? panic("no bucket configured")
bucket.put("notes/hello.txt", "Hello", content_type = "text/plain")!
note = bucket.get("notes/hello.txt")!
print("{note.text()!} ({note.content_type})")
print(bucket.signed_url("notes/hello.txt", expires_in = Duration.of_hours(1)))
bucket.delete("notes/hello.txt")!
```

## How requests are made

Every request is signed with AWS signature version 4, in its headers, with the SHA-256 of its body. A signed URL is signed in its query and leaves the body unsigned, as S3 does. Keys are encoded as S3 wants (`a b.txt` as `a%20b.txt`).

Requests go through the [`http` module](http.md), so they need libcurl like it, and are ordered like its requests: by URL, which here is the key. Two `put`s of one key happen in the order they are written, a `get` after a `put` of the same key waits for it, and reads of one key may overlap. Requests for different keys run at the same time.

The whole file is held in memory, both ways: buckets suit pictures and documents, not files of several gigabytes.
