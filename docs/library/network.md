# Connections and packets

`from network import Connection, Listener, PacketSocket, Packet, NetworkError`

What is below HTTP: TCP connections, with TLS or without, a port that takes them, and UDP packets. Use it to speak a protocol the library has no module for. For web requests see [`http`](http.md), for a web server [`server`](server.md), and for messages both ways with a web server [`WebSocket`](http.md#websocket-a-connection-both-ways).

## `Connection`

`Connection.connect(host, port)` connects to a server. Open it in a [`with` block](../tutorial.md#resources-with), which closes it at the end:

```destrier check
from network import Connection

with time_server = Connection.connect("time.example.com", 13)! {
    print(time_server.receive_line()! ?? "no answer")
}
```

- `connect(host, port, secure, timeout)` takes, optionally: `secure = true` to speak TLS, checking that the server's certificate is `host`'s and is trusted by the system (or by the file `SSL_CERT_FILE` names); and the `timeout` to connect (30 seconds).
- `send(bytes)` and `send_text(text)` send all of it, waiting when the other end is slow.
- `receive(most = 65536)` gives the bytes that have come, waiting for one at least. TCP carries a stream: two sends may come in one receive, and one send in several.
- `receive_exactly(count)` gives the next `count` bytes, for a protocol that says how long each message is. It takes 256 MB at most, and fails when the connection ends before them.
- `receive_line()` gives the next line, without its `\n` or `\r\n`, 16 MB at most.
- `lines()` and `chunks()` give the lines, or the bytes, as they come, for a `for`. They stop when the connection ends, whether it was closed or lost.
- `finish()` tells the other end that nothing more comes, while still receiving; `close()` ends the connection.
- `host` and `port` are the address of the other end.

`receive` and `receive_line` give `none` once the other end has ended the connection. Each takes a `timeout`. Past it they fail with a `NetworkError` whose `timed_out` is true; the connection is still good, and nothing that came is lost. [`within`](random-and-time.md) works around them too.

## `Listener`

`Listener.open(port)` takes the connections made to a port of the machine. `serve` calls a function for each one, many at the same time, and closes it after:

```destrier
from network import Connection, Listener, NetworkError
from time import first_of

fun echo(connection: Connection) {
    for line in connection.lines() {
        connection.send_text("you said {line}\n")! {
            ()
        } else {
            print("the client left")
        }
    }
}

fun asked(port: Int) -> String ! NetworkError {
    with client = Connection.connect("127.0.0.1", port)! {
        client.send_text("hello\n")!
        client.receive_line()! ?? ""
    }
}

// A program would only call `listener.serve(echo)`; here it talks to itself.
fun example(listener: Listener) -> String {
    fun serving() -> String {
        listener.serve(echo)
        ""
    }
    fun asking() -> String {
        match asked(listener.port) {
            Failure(error) => "{error}"
            answer => answer
        }
    }
    first_of([serving, asking])
}

with listener = Listener.open(0)! {
    print(example(listener))
}
```

```text output
you said hello
```

- `open(port, host = "127.0.0.1")`: port 0 picks a free one, which `listener.port` tells. Only programs of the same machine can connect, unless `host` is `"0.0.0.0"` (or `"::"`, for IPv6 too): every address of the machine.
- `serve(answer)` goes on until the listener is closed or the program stops. A panic in `answer` is written on the error output and ends its connection, not the program.
- `accept()` waits for one connection, and `connections()` gives them one after another, for a program that answers one at a time. Close each one: with a `with` block for `accept()`.

## Packets: `PacketSocket`

UDP sends packets on their own, without a connection. Each comes whole, or not at all: a few get lost, and they may come in another order.

```destrier
from network import PacketSocket, NetworkError
from time import Duration

with here = PacketSocket.open(host = "127.0.0.1")! {
    with there = PacketSocket.open(host = "127.0.0.1")! {
        there.send("ping".to_bytes(), "127.0.0.1", here.port)!
        packet = here.receive(timeout = Duration.of_seconds(5))! ?? fail NetworkError("closed")
        print("{packet.bytes.to_text()!} from {packet.host}")
    }
}
```

```text output
ping from 127.0.0.1
```

`open(port = 0, host = "0.0.0.0")` opens a port, any free one by default. `send(bytes, host, port)` sends a packet, of 65,507 bytes at most; up to about 1,200 pass on every network. `receive()` waits for the next `Packet` (its `bytes`, and the `host` and `port` that sent it), and `packets()` gives them as they come.

## Effects

What is done with connections, listeners and packet sockets happens in the order it is written, one thing after another: a receive may be for an answer to the send before it. To wait for two at once, use [`first_of`](random-and-time.md) or `serve`. Closing a listener or a socket from another function ends what waits for it.

The module is for programs and apps. A web page cannot open such connections: it has [`fetch`](browser.md) and websockets.
