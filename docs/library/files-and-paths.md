# Files and paths

Two modules: `files` reads and changes files and folders, and `path` works on path text without touching the disk.

```destrier
from files import read_file, write_file
from path import join
```

## `files`

| Function | Gives | Notes |
| --- | --- | --- |
| `read_file(path)` | `String ! FileError` | The whole file, as UTF-8 text; fails when it is not UTF-8 |
| `read_bytes(path)` | `Bytes ! FileError` | The whole file, as [`Bytes`](text-lists-numbers.md#bytes): any file, a picture or a zip |
| `write_file(path, contents)` | `Unit ! FileError` | Creates the file or replaces its contents, text or bytes |
| `append_file(path, contents)` | `Unit ! FileError` | Adds text or bytes to the end; creates a missing file |
| `delete_file(path)` | `Unit ! FileError` | Files only, not folders |
| `file_exists(path)` | `Bool` | `true` for folders too |
| `list_folder(path)` | `List<String> ! FileError` | The names inside the folder, sorted |
| `create_folder(path)` | `Unit ! FileError` | Makes missing parent folders too; an existing folder is fine |
| `delete_folder(path)` | `Unit ! FileError` | The folder and everything in it |
| `copy_file(path, to)` | `Unit ! FileError` | Copies one file, of any size, with its permissions; replaces `to` |
| `move_file(path, to)` | `Unit ! FileError` | Moves or renames a file or a folder; replaces a file at `to` |
| `file_info(path)` | `FileInfo ! FileError` | `size` in bytes, `modified` (an [`Instant`](random-and-time.md)), `is_folder` and `permissions` (`rw-r--r--`) |
| `is_folder(path)` | `Bool` | `false` for a file, and when nothing is there |
| `set_permissions(path, permissions)` | `Unit ! FileError` | Who may read, write and run it: `"rwxr-xr-x"` is a program anyone can run. The owner, the group and everyone else, three letters each. Windows only keeps whether the owner may write |
| `read_lines(path)` | `Generator<String ! FileError>` | The lines of a file one at a time, for files of any size |
| `temporary_folder()` | `TemporaryFolder ! FileError` | A new empty folder, deleted by its `with` block (below) |

A failure is a `FileError { path, message }`, whose `to_string()` gives `path: message`, with the operating system's message. `read_file` on a file that is not UTF-8 fails with `not UTF-8 text at byte N (read it with read_bytes)`.

`contents` is text or bytes: any value with a `to_bytes()` method.

```destrier
from files import read_file, write_file, append_file, delete_file, file_exists, list_folder, create_folder

create_folder("notes")!
write_file("notes/todo.txt", "buy milk\n")!
append_file("notes/todo.txt", "call Ada\n")!
print(read_file("notes/todo.txt")!.lines().join(", "))
print(list_folder("notes")!.join(" "))
delete_file("notes/todo.txt")!
print(file_exists("notes/todo.txt"))

match read_file("missing.txt") {
    Failure(error) => print(error)
    text => print(text)
}
```

```text output
buy milk, call Ada
todo.txt
false
missing.txt: No such file or directory
```

### Large files, copies and details

`read_lines` reads a file in parts and holds only one part at a time, so a log of several gigabytes takes no more memory than a small one. Each line comes as a `String ! FileError`, since the disk may fail in the middle:

```destrier
from files import write_file, copy_file, move_file, file_info, is_folder, read_lines, create_folder

create_folder("logs")!
write_file("logs/today.txt", "start\nerror: disk\nstop\n")!
for line in read_lines("logs/today.txt") {
    text = line!
    if text.starts_with("error") {
        print(text)
    }
}

copy_file("logs/today.txt", "logs/copy.txt")!
move_file("logs/copy.txt", "logs/yesterday.txt")!
info = file_info("logs/yesterday.txt")!
print("{info.size} bytes, a folder: {info.is_folder}")
print(is_folder("logs"))
```

```text output
error: disk
23 bytes, a folder: false
true
```

`move_file` also works from one disk to another, by copying then deleting. In an `atomic` block, a copy and a move of a file happen when the block succeeds; a folder cannot be moved there.

### Effects

Each file is a target, named by its path. Reads (`read_file`, `file_exists`, `list_folder`) of a file may overlap one another; a write (every other function) waits for every earlier read and write of its file, and a read waits for the last write before it. Effects on different files run at the same time.

A folder is the same target as everything inside it, so `list_folder("logs")` waits for an earlier `append_file("logs/today.txt", ...)`, and `write_file("notes/todo.txt", ...)` waits for an earlier `create_folder("notes")`. Two siblings are different targets, though: `create_folder("notes/2026")` makes `notes` as well, but a later `write_file("notes/todo.txt", ...)` does not wait for it, since `notes/todo.txt` is not inside `notes/2026`. Create the folder you are about to write into, as the example above does with `create_folder("notes")`. Two paths that are the same file after removing `.` and `..` are one target. When a path is only known while the program runs, the compiler compares the paths then.

### Temporary folders

`temporary_folder()` makes a new, empty folder in the system's temporary folder (`TMPDIR`, else `/tmp`), with a name no other folder has and readable by this user only. It gives a `TemporaryFolder`: `path` is where it is, `file(name)` the path of a file inside it, and `close()` deletes it with everything in it. Use it in a [`with` block](../tutorial.md#resources-with), which closes it when the block ends, also when the block leaves early:

```destrier
from files import temporary_folder, write_file, read_file, file_exists

fun draft() -> String ! FileError {
    with folder = temporary_folder()! {
        write_file(folder.file("draft.txt"), "first draft")!
        read_file(folder.file("draft.txt"))!
    }!
}

print(draft()!)
```

```text output
first draft
```

Deleting the folder can fail, so the `with` gives `String ! FileError` and the `!` after the block passes that failure up. Inside an `atomic` block, `delete_folder` (and so the end of the `with`) removes the folder when the block succeeds.

### Inside `atomic`

Inside an [`atomic` block](../tutorial.md#atomic-blocks), writes, appends and deletions are staged in temporary files and happen together when the block succeeds; a failed block leaves every file as it was. The block's own reads see its staged changes. Folders a failed block created are removed again if they are empty.

```destrier
from files import write_file, read_file, file_exists

fun replace_both(text: String) -> Unit ! FileError {
    atomic {
        write_file("a.txt", text)!
        write_file("missing-folder/b.txt", text)!     // fails: no such folder
    }
}

write_file("a.txt", "old")!
match replace_both("new") {
    Failure(_) => print("not replaced")
    succeeded => succeeded
}
print(read_file("a.txt")!)
```

```text output
not replaced
old
```

## `path`

The `path` module is written in Destrier ([library/path.dst](../../library/path.dst)). It works on text with `/` separators and never looks at the disk, so its functions are pure.

| Function | Gives | Example |
| --- | --- | --- |
| `join(first, second)` | `String` | `join("notes", "todo.txt")` is `notes/todo.txt`; an absolute `second` replaces `first` |
| `parts(path)` | `List<String>` | `parts("/a//b/")` is `a`, `b` |
| `name(path)` | `String?` | `name("notes/todo.txt")` is `todo.txt`; `none` for `""` and `/` |
| `parent(path)` | `String?` | `parent("notes/todo.txt")` is `notes`; `none` for `todo.txt` |
| `media_type(path)` | `String` | The media type its extension says: `media_type("photo.png")` is `image/png`; `application/octet-stream` when it says none |
| `extension(path)` | `String?` | `extension("photo.jpeg")` is `jpeg`; `none` for `notes` and `.profile` |
| `stem(path)` | `String?` | `stem("photo.jpeg")` is `photo` |
| `is_absolute(path)` | `Bool` | Starts with `/` |
| `normalize(path)` | `String` | `normalize("a/./b/../c")` is `a/c` |

```destrier
from path import join, parts, name, parent, extension, stem, is_absolute, normalize

file = join("photos/2026", "beach.jpeg")
print(file)
print(parts(file).join(" | "))
print(name(file) ?? "")
print(parent(file) ?? "")
print(extension(file) ?? "none")
print(stem(file) ?? "")
print(extension("notes") ?? "none")
print(is_absolute(file))
print(join("photos", "/tmp/a.txt"))
print(normalize("photos/./2026/../2025/x.jpeg"))
```

```text output
photos/2026/beach.jpeg
photos | 2026 | beach.jpeg
beach.jpeg
photos/2026
jpeg
beach
none
false
/tmp/a.txt
photos/2025/x.jpeg
```

A project file named `files.dst` or `path.dst` makes `from files import ...` or `from path import ...` an error until one of them is renamed.
