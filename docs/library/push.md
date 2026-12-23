# Push notifications from a server

`from push import Pusher, Apple, Google, Notification, SendError, google_account`

The `push` module sends notifications from a server to the phones its app runs on: through Apple's push service (APNs) to iPhones and iPads, and through Firebase Cloud Messaging to Android phones. The app gets its token with `ask_push` and gives it to the server (see [Push notifications](device.md#push-notifications)); the server keeps it with the person, and sends to it.

```destrier check
from server import Server
from push import Pusher, Apple, Notification, google_account
from files import read_file

fun text(path: String) -> String {
    match read_file(path) {
        Failure(error) => panic("cannot read {path}: {error}")
        found => found
    }
}

// The keys, read as they are needed (the module keeps the tokens it makes
// with them, not the keys).
fun pusher() -> Pusher {
    google = match google_account(text("service-account.json")) {
        Failure(error) => panic(error.message)
        account => account
    }
    Pusher(
        apple = Apple("ABCDE12345", "KEY1234567", text("AuthKey_KEY1234567.p8"), "org.example.chat"),
        google = google,
    )
}

app = Server()

@app.post("/rooms/{room}/ping")
fun ping(room: String, token: String) -> String {
    match pusher().send(token, Notification(title = "Ann", body = "See you at 8", data = Map("room" -> room))) {
        Failure(error) => if error.gone { "forget this token" } else { "not sent: {error.message}" }
        _ => "sent"
    }
}
```

`send(token, notification)` picks the service by the token (`ask_push` gives `apple:...` on iOS, `google:...` on Android and `web:...` in a page), and fails with a `SendError`: its `message`, the service's HTTP `status` when it answered, and `gone`, true when the token no longer reaches the app (it was uninstalled, or the token is not the app's). Forget a token that is `gone`.

## What a notification holds

| Field | |
| --- | --- |
| `title`, `body` | What shows. With neither, nothing shows: the app gets the data in `on_push` if it runs (iOS also wakes it in the background for a few seconds) |
| `data` | Texts by name, given to the app with it (`Push.data`) |
| `badge` | The number on the app's icon (iOS; Android launchers that show one) |
| `sound` | Whether the phone plays its sound (iOS; on Android, the notification channel's) |
| `group` | A newer notification of the same group replaces the one shown |

## Apple

In the Apple Developer account, under Certificates, Identifiers & Profiles, make a key with Apple Push Notifications service (APNs) enabled, and download its `.p8` file (once: Apple keeps no copy). `Apple(team, key_id, key, topic)` takes the team's ID, the key's ID, the `.p8` file's text, and the app's bundle ID. One key works for every app of the team.

The module signs a token with the key (ES256) and uses it for 50 minutes, as Apple asks. A token from an app built for development (`aps-environment` development in its profile) goes to Apple's development server, the others to production: the app's token says which.

Apple's service speaks only HTTP/2: the server's libcurl must have it (it does on Debian, Ubuntu, macOS and in the Docker image).

## Google

In the Firebase project, under Project settings, Service accounts, generate a private key: a JSON file. `google_account(json)` reads it into a `Google` (the project's ID, the account's email and its key). The module signs a token with the key (RS256), trades it for an access token, and uses that until a few minutes before it ends.

Android apps get data messages, with the title and body among the data: the app shows the notification itself (so a tap gives the app the whole notification, and the app in front gets it instead of a notification).

## Pages

A page opened in a browser gets notifications too, also while it is closed, through the push service of the browser's maker. The server needs a pair of keys. Make them once, and keep them with its other secrets, since the pages that subscribed with one pair are not reached with another:

```destrier check
from push import web_keys

keys = web_keys()
print("public  {keys.first}")
print("private {keys.second}")
```

```destrier check
from push import Pusher, Web, Notification
from system import environment

pusher = Pusher(
    web = Web(
        public_key = environment("PUSH_PUBLIC") ?? "",
        private_key = environment("PUSH_PRIVATE") ?? "",
        contact = "mailto:ann@example.com",
    ),
)
match pusher.send("web:...", Notification(title = "Ann", body = "See you at 8")) {
    Failure(error) => print("not sent: {error.message}")
    _ => print("sent")
}
```

The page asks with the public key, `ask_push(done, web_key = "...")`, and gives its token (`web:...`) to the server like an app does. `contact` tells the push services who to write to when something is wrong with what the server sends.

- The notification is encrypted for that one browser (RFC 8291), so the push service cannot read it, and signed with the private key (RFC 8292). It holds 3,993 bytes at most, `data` included.
- The browser shows it by itself, with the icon of an [offline page](browser.md#without-a-network) when there is one, unless the page is in front: then the page gets it in `on_push`. A click opens the page, and gives it to `on_push` with `opened` true.
- Browsers show something for every notification, so one with no title and no body shows the page's name.
- The token holds the address to send to, and comes from whoever opened the page. The module sends only to the push services of Chrome, Edge, Firefox and Safari; `PushServers(web = [...])` names others.

## Tests

`Pusher(servers = PushServers(...))` sends to other addresses, such as a stand-in served by the test (`tests/push.rs` does).
