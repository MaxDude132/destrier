# ZIP archives

`from zip import ZipFile, ZipError, zip_bytes, unzip, gzip, gunzip, crc32`

The `zip` module makes several files into one, and takes them out again. It works in programs, servers and apps, and in pages too, where a browser asks before it saves a second file: one archive is saved with a single `save_file`.

| Function | Gives | |
| --- | --- | --- |
| `zip_bytes(files, compress = true)` | `Bytes` | The archive of `files`, a `List<ZipFile>`, in their order |
| `unzip(archive, most = 1000000000)` | `List<ZipFile> ! ZipError` | The files of an archive, its folders left out |
| `gzip(data)` | `Bytes` | A text or bytes compressed as `.gz` files are: one piece of data, no name |
| `gunzip(bytes, most = 1000000000)` | `Bytes ! ZipError` | What gzip compressed; refused past `most` bytes |
| `crc32(data)` | `Int` | The CRC-32 of a text or of bytes, from 0 to 4294967295 |

A `ZipFile` has a `name`, with `/` between folders, and `bytes`.

```destrier
from zip import ZipFile, zip_bytes, unzip

archive = zip_bytes([
    ZipFile("notes/today.txt", "Buy milk".to_bytes()),
    ZipFile("notes/long.txt", "la ".repeat(1000).to_bytes()),
])
print(archive.length() < 1000)
for file in unzip(archive)! {
    print("{file.name}: {file.bytes.length()} bytes")
}
```

```text output
true
notes/today.txt: 8 bytes
notes/long.txt: 3000 bytes
```

Files are compressed with DEFLATE, or stored as they are when that saves nothing. `compress = false` stores them all, which is quicker for files that would hardly get smaller: photos, videos, Ogg sounds. The same files always make the same archive, since every file is dated 1980-01-01.

An archive from someone else can be made to do harm, so `unzip` refuses:

- files of more than `most` bytes together (1 GB unless said otherwise): a small archive can hold gigabytes of zeros. In a server, give the most your program expects;
- a name that leads out of the folder the files would be put in (`../passwords`, `/etc/hosts`, `C:\file`);
- damaged files, whose CRC-32 is not the one the archive gives.

Archives with a password, archives over 4 GB (ZIP64) and files compressed another way than DEFLATE are refused too. A `ZipError` has a `message`, and its `status()` is 422, so a server handler may pass it on.

`crc32` tells whether bytes were damaged, as ZIP, gzip and PNG use it. It does not protect against someone changing them on purpose: [`hashing.sha256`](hashes-and-ids.md) does.

```destrier
from zip import crc32

print(crc32("123456789"))
```

```text output
3421780262
```
