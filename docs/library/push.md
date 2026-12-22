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

`send(token, notification)` picks the service by the token (`ask_push` gives `apple:...` on iOS and `google:...` on Android), and fails with a `SendError`: its `message`, the service's HTTP `status` when it answered, and `gone`, true when the token no longer reaches the app (it was uninstalled, or the token is not the app's). Forget a token that is `gone`.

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

## Tests

`Pusher(servers = PushServers(...))` sends to other addresses, such as a stand-in served by the test (`tests/push.rs` does).
