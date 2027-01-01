# Signing in with Google, GitHub and others

`from oauth import oauth, google, github, oidc, Provider, OAuthUser`

The `oauth` module lets people sign in to a web app with an account they already have: Google, GitHub, or any provider that speaks OpenID Connect (Microsoft, GitLab, Apple, Auth0, Keycloak...). It is a ready-made middleware for the server's `middleware` list, beside `sessions(...)`: it sends the browser to the provider, checks what comes back, and hands the app's own handler an `OAuthUser`. The handler decides what that person is in the app (an existing user, a new one, or nobody) and answers `SignIn(...)`, like any sign-in handler (see [Signing in](server.md#signing-in)).

## Signing in

```destrier check
from server import Server, SignIn, SignedIn, sessions
from oauth import oauth, google, github, OAuthUser
from sql import sqlite, SqlError
from system import environment

database App on sqlite("app.db") {
    table User {
        name: String
        email: String?
    }
    // Who may sign in as each user: one row per provider account.
    table Login {
        provider: String
        subject: String
        user: User on delete cascade
    }
}

app = Server(middleware = [
    sessions(environment("SECRET") ?? panic("no SECRET")),
    oauth([google(), github()], environment("SECRET") ?? panic("no SECRET")),
])

class Unavailable {
    message: String

    fun status() -> Int {
        503
    }

    fun from(error: SqlError) -> Unavailable {
        Unavailable(error.message)
    }
}

// Where Google and GitHub send the browser back.
@app.get("/oauth/{provider}/callback")
fun signed_in(provider: String, who: OAuthUser) -> SignIn<Int> ! Unavailable {
    known = Login.filter(Login.provider == who.provider && Login.subject == who.subject).first()!
    user_id = known? {
        known.user_id
    } else {
        user = User.create(who.name ?? "someone", email = who.email)!
        Login.create(who.provider, who.subject, user.id)!
        user.id
    }
    SignIn(user_id, redirect = who.next)
}

@app.get("/me")
fun me(user_id: SignedIn<Int>) -> String {
    "user {user_id}"
}

app.serve(port = 8000)!
```

A link or button to `/oauth/google` (or `/oauth/github`) starts signing in; `/oauth/google?next=/inbox` comes back to `/inbox` once signed in (`who.next`). What happens:

1. At `/oauth/google`, the middleware makes a random `state`, a PKCE verifier and, for OpenID Connect, a `nonce`, keeps them in a cookie sealed with the secret for 10 minutes, and sends the browser to Google's sign-in page with the state and the verifier's SHA-256 (the PKCE challenge, S256).
2. The person signs in at Google, which sends the browser back to `/oauth/google/callback?code=...&state=...`.
3. The middleware checks that the state is the cookie's, trades the code (with the verifier and the app's client secret) for the person's identity at Google's token endpoint, and clears the cookie.
4. It passes the request on to the app, with the identity attached: the handler's `OAuthUser` parameter. Anything the handler answers goes back to the browser; `SignIn(...)` signs the person in.

A request to `/oauth/{name}` for a name that is not one of the providers is the app's own, and so is every other path. An `OAuthUser` parameter on another route is a 400: only the callback has one.

## Linking accounts

`OAuthUser` holds what the provider says about the person:

| Field | Type | What it is |
| --- | --- | --- |
| `provider` | `String` | The provider's name: `"google"`, `"github"`... |
| `subject` | `String` | The person's id at the provider. It never changes; an email can |
| `email` | `String?` | Their email, when the provider gives it |
| `email_verified` | `Bool` | Whether the provider checked that the email is theirs |
| `name` | `String?` | Their name (GitHub's login when they have none) |
| `picture` | `String?` | Their picture's URL |
| `next` | `String` | Where to go once signed in: the start's `next` when it was a path of this site, `/` otherwise |
| `claims` | `String` | Everything the provider said, as JSON: the ID token's claims, or GitHub's user |

The module keeps nothing: the app links an identity to its own users, as above. Link by `provider` and `subject`, which no one else can take. Matching an existing user by email is fine only when `email_verified` is true; an unverified email could be anyone's. To let a signed-in user add a second provider, read `SignedIn<Int>?` in the callback too and add a `Login` row for that user instead of creating one.

The admin keeps its own users and passwords; it does not sign in with a provider.

## Providers

| Function | Sign-in with | Settings from the environment |
| --- | --- | --- |
| `google()` | Google accounts (OpenID Connect, scopes `openid email profile`) | `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET` |
| `github()` | GitHub (OAuth app or GitHub app, scopes `read:user user:email`) | `GITHUB_CLIENT_ID`, `GITHUB_CLIENT_SECRET` |
| `oidc(name, issuer)` | Any OpenID Connect provider, from its issuer URL | `{NAME}_CLIENT_ID`, `{NAME}_CLIENT_SECRET` |

Each also takes `client_id`, `client_secret` and `scopes` to set them in the code; a client id or secret that is neither given nor in the environment stops the program as it starts, naming the variable. Register the app at the provider with the callback URL `https://your-site/oauth/{name}/callback` (`http://localhost:8000/oauth/google/callback` while developing).

`oidc` reads the provider's endpoints from `{issuer}/.well-known/openid-configuration` when someone signs in: `oidc("microsoft", "https://login.microsoftonline.com/{tenant}/v2.0")`, `oidc("gitlab", "https://gitlab.com")`. Its name is the path's: `/oauth/microsoft`. The issuer and the token endpoint it names must be `https://` addresses (or on this machine, to try things out), and the document must speak for the issuer's own site.

A provider written out, for one that is neither (or a test's fake one), is a `Provider`:

```destrier check
from oauth import Provider

provider = Provider(
    "example",
    "client id",
    "client secret",
    ["openid", "email"],
    authorize_url = "https://id.example.com/authorize",
    token_url = "https://id.example.com/token",
    issuer = "https://id.example.com",
    // Extra values for the sign-in page.
    parameters = Map("prompt" -> "select_account"),
)
```

`kind` is `"oidc"` (the default: the identity is the ID token's) or `"github"` (the identity is read from GitHub's API at `issuer`).

## The middleware's settings

`oauth(providers, secret, path = "/oauth", base_url = "", failed = "")`:

| Setting | What it does |
| --- | --- |
| `providers` | The providers to offer |
| `secret` | Seals the sign-in cookie; 32 characters or more (the sessions' secret will do) |
| `path` | Where the providers' paths start: `{path}/{name}` and `{path}/{name}/callback` |
| `base_url` | The site's address for the callback URL (`https://example.com`), when the request's own scheme and host are not what the browser sees, behind some proxies |
| `failed` | Where to send the browser when signing in fails, with `?error=...`; empty, the failure is answered as JSON, a 400 or a 502 |

The `error` given to `failed` is the provider's own (`access_denied` when the person said no, `invalid_grant` for a code already used) or one of: `expired` (the cookie is missing or more than 10 minutes old: the sign-in was started in another browser, or long ago), `state` (the state does not match), `code` (no code came back), `token` (the ID token is not for this app, from another issuer, expired, or for another sign-in) and `provider` (the provider could not be reached or answered something unreadable).

## What is checked

- **State**: a random value in the sealed cookie must come back unchanged, so another site cannot make a browser sign in as someone else (login CSRF).
- **PKCE (S256)**: the code is useless without the verifier, which never leaves the server and the sealed cookie, even to someone who saw the callback URL.
- **The ID token**: its issuer is the provider's, its audience is the app's client id, it has not expired, and its `nonce` is the one sent for this sign-in. Its signature is not checked: it came straight from the provider's token endpoint over HTTPS, which OpenID Connect allows in place of the signature (OpenID Connect Core 3.1.3.7).
- **`next`**: only a path of the same site (`/inbox`, not `//evil.example`, `https://...` or one with a backslash or a tab, which browsers read as another site's), so a link cannot send someone elsewhere once they signed in.
- The cookie is `HttpOnly`, `SameSite=Lax` (the provider's redirect back is a top-level navigation, which carries it) and `Secure` over HTTPS, for the `path` only.

## Websockets

A websocket's `on_open` reads `SignedIn<T>` like a route: signing in with a provider then opening a websocket needs nothing more. See [Websockets](server.md#websockets).
