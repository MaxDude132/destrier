# The admin

`from admin import Admin, Administrator, Message`

The `admin` module gives a database a ready-made admin: pages at `/admin` that list, search, filter, sort, create, edit and delete the rows of every table, with nothing else written. The compiler reads the `database` block and writes both the API (under `/admin/api`) and the page (a browser page built with the program, like any [page](browser.md)). A class annotated with a table changes how that table is shown and edited.

## Adding an admin

`Admin(Blog)` describes the admin of the database `Blog`; a server serves it with its `admin` setting. Signing in uses the server's [sessions](server.md), so the server needs the `sessions(...)` middleware:

```destrier check
from sql import sqlite
from server import Server, sessions
from system import environment
from admin import Admin

database Blog on sqlite("blog.db") {
    table Author {
        name: String
    }
    table Post {
        title: String
        body: String = ""
        published: Bool = false
        author: Author
    }
}

admin = Admin(Blog, title = "Blog admin")
app = Server(
    admin = admin,
    middleware = [sessions(environment("SECRET") ?? "change this secret, 32 characters or more")],
)
app.serve()!
```

`dst dev blog.dst` (or the built program) then answers at `http://localhost:8000/admin`. The settings of `Admin`, read when the program is built, so each is a plain value:

| Setting | Type | Default | What it does |
| --- | --- | --- | --- |
| database | | | The database, first and without a name |
| `title` | `String` | `"Admin"` | The page's title and header |
| `per_page` | `Int` | `50` | Rows on one page of a list, from 1 to 1000 |

The admin's routes are left out of the server's [API documents](server.md) (`/openapi.json`).

## Accounts

The admin keeps its own accounts: it adds a table `AdminUser` (`name`, `password` hashed with Argon2, `joined`) to the database, and `dst migrations make` on the program that holds the admin writes it into the migrations like any table ([migrations](sql.md)). Another program of the project that imports the database without its admin (a seed script, a one-off task) works on the same database: with migrations it accepts the accounts table they make, and the database it creates has it; without migrations, the program with the admin adds the table to a database that has every other declared table. Accounts are added from the command line:

```sh
dst admin user add blog.dst max
```

It asks for the password twice (8 characters or more), or reads it from `DESTRIER_ADMIN_PASSWORD` when that is set, which suits deployment scripts. The built program takes the same command, so a machine that only has the executable (a server, the slim stage of the [Dockerfile](../deployment.md)) adds accounts to its own database; the program's statements do not run then:

```sh
./blog admin user add max
```
 Every account may see and change everything; a table's admin class narrows that (below). Sign-in sessions last as long as the server's sessions.

## The page

The page lists the tables on the left. A table's list shows its first five columns (other than `id`), 50 rows to a page, and a click on a column's name sorts by it. The search box searches as you type, through the table's text columns, ignoring the case of letters (accented ones too), on SQLite as on Postgres, MySQL and MariaDB. Filters are offered for `Bool`, enum, reference, `Date` and `Instant` columns. A click on a row opens it in a panel beside the list, with a form for each column: a checkbox for a `Bool`, a list for an enum, a searchable list of the other table's rows for a reference, date pickers for dates. Saving checks the row first, and a mistake is shown under its field.

`Ctrl+K` (`⌘K` on a Mac) opens a box that jumps to any table or row by its name; `Escape` closes the panel or the box. The page's address follows what is shown (`/admin?table=post&search=hello&id=7`), so it can be shared, reloaded or bookmarked.

The page is styled with [Tailwind](https://tailwindcss.com) classes, loaded from Tailwind's CDN when the page opens.

## Changing a table's admin

A class annotated with `@admin.table(Table)`, in any file of the program, changes that table's admin. Its fields are settings, read when the program is built; each needs its type, and is written as a plain value:

```destrier check
from sql import sqlite
from server import Server, sessions, Invalid
from admin import Admin, Administrator, Message
from ui import Ui, text

database Blog on sqlite("blog.db") {
    table Author {
        name: String
    }
    table Post {
        title: String
        body: String = ""
        published: Bool = false
        author: Author
    }
}

admin = Admin(Blog)
app = Server(admin = admin, middleware = [sessions("change this secret, 32 characters or more")])

@admin.table(Post)
class PostAdmin {
    columns: List<String> = ["title", "published", "author"]
    search: List<String> = ["title", "body"]
    order: String = "-id"
    labels: Map<String, String> = Map("published" -> "Live")
    widgets: Map<String, String> = Map("body" -> "markdown")

    fun label(post: Post) -> String {
        post.title
    }

    fun validate(post: Post) -> Post ! Invalid {
        if post.title.is_empty() {
            fail Invalid("a title is needed", field = "title")
        }
        post
    }

    fun can_delete(by: Administrator, post: Post) -> Bool {
        !post.published
    }

    fun view_title(post: Post) -> Ui<Message> {
        text(post.title.uppercase())
    }

    fun action_publish(posts: List<Post>) -> String ! Invalid {
        if posts.is_empty() {
            fail Invalid("pick some posts")
        }
        "{posts.length()} published"
    }
}
```

The settings, all optional:

| Setting | Type | What it does |
| --- | --- | --- |
| `columns` | `List<String>` | The columns the list shows, in order; a `column_<name>` method (below) adds one |
| `search` | `List<String>` | The text columns the search box searches |
| `filters` | `List<String>` | The columns offered as filters (`Bool`, enum, reference, `Date`, `Instant`) |
| `order` | `String` | The list's order before a column is clicked: a column, `-` first for the largest first |
| `read_only` | `List<String>` | Columns shown in the form but not changed by it |
| `hidden` | `List<String>` | Columns left out of the form (they keep their value, or their default on a new row) |
| `label` | `String` | The table's name in the page (`"Posts"` by default, from `Post`) |
| `labels` | `Map<String, String>` | A column's name in the page |
| `widgets` | `Map<String, String>` | How a text column is edited: `text`, `textarea`, `markdown`, `password`, `email`, `url`, `color`, `file` or `image` (below) |
| `slugs` | `Map<String, String>` | Text columns the form fills from another as you type: `Map("slug" -> "title")` makes `Élan & café` `elan-cafe`, until the slug is changed by hand. A plain slug filled from a translated column follows its default language; between two translated columns, each language follows its own |
| `editable` | `List<String>` | Columns of `columns` changed in the list itself, without opening the row: a checkbox for a `Bool`, a list for an enum, an input for a number, a date or text. A change is saved when the box is left, with the row's `validate` and `can_edit`, as from the panel |

A [many-to-many relation](sql.md#many-to-many-relations) (`technologies: List<Technology>`) is a field of the form: the linked rows, each with a button taking it out, and a search box offering the rows that can be added. Saving the row sets its links. A relation declared `through` a table of the database is edited through that table instead, which the admin lists like any other; the tables made for relations are not listed.

A [translated column](sql.md#translated-columns) (`title: Translated<String>`) has a box for each of the database's languages, the default first; it is shown, searched and sorted in the default language, and its `widgets` setting may make the boxes `textarea` or `markdown`. Creating or changing a row takes it as an object of languages (`"title": {"en": "Hello", "fr": "Bonjour"}`): the languages left out keep their values, and the default language is needed.

A `file` or `image` column holds a path in the server's media folder ([storing files](server.md#storing-files)). Its form uploads the chosen file at once, through `POST /admin/api/<table>/files/<column>`, which stores it under the table's name (`media/author/k3Zq...Xw.png`) and fills in the path; the row keeps it once saved. An `image` column takes only PNG, JPEG, GIF, WebP and AVIF pictures, checked from their bytes with the server's `upload_limit` and `image_pixels` limits, and shows the picture in the list and the form. With a bucket as the server's `media`, these files go to the bucket instead, under the same paths ([files in a bucket](server.md#files-in-a-bucket)). Files no row uses any more are not deleted.

A reference column is named either way, `author` or `author_id`. A setting that names no column, or a column that cannot be searched or filtered, is an error when the program is built.

The methods, also optional, each taking the table's row class:

| Method | What it does |
| --- | --- |
| `label(row) -> String` | The row's name: in references to it, the panel's title and `Ctrl+K`. By default the first text column, or `Post 7` |
| `validate(row) -> Row ! Invalid` | Checks (or changes) a row before it is saved; its `Invalid` is shown under the `field` it names |
| `can_view(by: Administrator, row) -> Bool` | Whether the row is listed and shown to this account |
| `can_add(by: Administrator) -> Bool` | Whether this account may add rows to the table: without it, the list has no New button and `POST` answers 403 |
| `can_edit(by: Administrator, row) -> Bool` | Whether its form may be saved |
| `can_delete(by: Administrator, row) -> Bool` | Whether it may be deleted |
| `action_<name>(rows: List<Row>) -> String ! Invalid` | An action on the rows picked with the list's checkboxes; its text is shown when it is done, its `Invalid` when it fails |
| `column_<name>(row) -> String` | A column of the list computed on the server, which may use the database (`-> String ! SqlError`); named in `columns` and `labels` like a column, not sorted |
| `view_<column>(row) -> Ui<Message>` | How a column is shown in the list, with [widgets](ui.md) |
| `view_panel(row) -> Ui<Message>` | Something more shown in the row's panel, above the form |

An `Administrator` has the account's `id` and `name`. The `can_...`, `action_...` and `column_...` methods run on the server and may use the database; the `view_...` methods run in the browser, so they may only use what a page can ([browser](browser.md)) and the row they are given:

```destrier error
from sql import sqlite
from server import Server, sessions
from admin import Admin, Message
from ui import Ui, text

database Blog on sqlite("blog.db") {
    table Author {
        name: String
    }
}

admin = Admin(Blog)
app = Server(admin = admin, middleware = [sessions("change this secret, 32 characters or more")])

@admin.table(Author)
class AuthorAdmin {
    fun view_name(author: Author) -> Ui<Message> {
        found = match Author.all() {
            Failure(_) => []
            succeeded => succeeded
        }
        text("{author.name} of {found.length()}")
    }
}
```

```text output
error: the database is not available in the admin's page
  --> example.dst:18:23
   |
18 |         found = match Author.all() {
   |                       ^^^^^^^^^^ used by a view
   = help: `view_...` methods run in the browser: they get the row and may use its fields only

1 error found in example.dst
```

## The API

The page calls JSON routes under `/admin/api`, which a script may call too, signed in with the same session cookie: `POST /admin/api/sign-in` (`{"name": ..., "password": ...}`), `POST /admin/api/sign-out`, `GET /admin/api/me`, and for each table, by its name in lower case (`post`):

| Route | What it does |
| --- | --- |
| `GET /admin/api/post?search=&sort=&page=&where_<column>=` | A page of rows: `{"rows": [...], "total": 3, "page": 1, "pages": 1, "can_add": true}`. `sort` is a column, `-` first for the largest first; dates filter with `where_<column>_from` and `_to` |
| `GET /admin/api/post/7` | One row |
| `POST /admin/api/post` | A new row (201) |
| `PUT /admin/api/post/7` | A changed row |
| `DELETE /admin/api/post/7` | `{"deleted": 1}` |
| `POST /admin/api/post/actions/publish` | An action on `{"ids": [1, 2]}`: `{"message": "2 published"}` |
| `GET /admin/api/post/choices?search=` | Rows as `{"id", "label"}`, for the lists of references to the table |
| `POST /admin/api/author/files/photo` | A file for a `file` or `image` column, as a form with the field `file`: `{"path": "author/k3Zq...Xw.png"}` |
| `GET /admin/api/search?q=` | Rows of every table whose name matches, for `Ctrl+K` |

Each row comes as `{"row": {...}, "label": "...", "labels": {"author_id": "Ann"}, "can_edit": true, "can_delete": false, "many": {...}, "computed": {"posts": "3"}}`, where `computed` holds the values of the `column_...` methods and `many` holds the linked rows of each many-to-many relation (`{"technologies": [{"id": 1, "label": "Rust"}]}`) for one row, and is empty in lists. Creating or changing a row takes a relation as a list of ids (`"technologies": [1, 2]`); left out, the links stay as they are. A mistake answers `{"message": "...", "field": "...", "code": 422}`, with 401 when no one is signed in, 403 when a `can_...` method refuses and 404 for a row that is not there.
