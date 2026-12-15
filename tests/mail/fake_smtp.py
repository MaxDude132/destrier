"""A small SMTP server for the mail tests: no network needed.

    python3 fake_smtp.py MODE CERT KEY LOG

MODE is `plain` (no TLS offered), `starttls` (offers STARTTLS) or `tls` (TLS
from the first byte). The server prints its port on the first line of its
output, then serves until killed. It accepts any message, and appends each
to LOG as one JSON line: {"tls", "user", "sender", "recipients", "data"}.

Rules, to test refusals: a recipient whose address starts with `nobody@` is
refused (550); the user `wrong` cannot sign in (535); a message whose data
holds `REFUSE-AT-END` is refused after its data (554). Commands are logged
too, as {"command": ...} lines, without AUTH arguments.
"""

import base64
import json
import socket
import ssl
import sys
import threading

MODE, CERT, KEY, LOG = sys.argv[1:5]
lock = threading.Lock()


def log(entry):
    with lock:
        with open(LOG, "a", encoding="utf-8") as out:
            out.write(json.dumps(entry) + "\n")


def context():
    made = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    made.load_cert_chain(CERT, KEY)
    return made


class Session:
    def __init__(self, connection, encrypted):
        self.connection = connection
        self.reader = connection.makefile("rb")
        self.encrypted = encrypted
        self.user = None

    def send(self, text):
        self.connection.sendall(text.encode() + b"\r\n")

    def line(self):
        raw = self.reader.readline()
        if not raw:
            return None
        return raw.decode("utf-8", "replace").rstrip("\r\n")

    def upgrade(self):
        self.reader.close()
        self.connection = context().wrap_socket(self.connection, server_side=True)
        self.reader = self.connection.makefile("rb")
        self.encrypted = True

    def serve(self):
        self.send("220 fake.test ESMTP ready")
        sender = None
        recipients = []
        while True:
            line = self.line()
            if line is None:
                return
            word = line.split(" ")[0].upper()
            log({"command": line if word != "AUTH" else "AUTH " + line.split(" ")[1]})
            if word == "EHLO":
                offers = ["250-fake.test", "250-8BITMIME", "250-SMTPUTF8"]
                if MODE == "starttls" and not self.encrypted:
                    offers.append("250-STARTTLS")
                offers.append("250 AUTH PLAIN LOGIN")
                for offer in offers:
                    self.send(offer)
            elif word == "STARTTLS":
                self.send("220 go ahead")
                self.upgrade()
            elif word == "AUTH":
                parts = line.split(" ")
                if parts[1].upper() == "PLAIN":
                    decoded = base64.b64decode(parts[2]).split(b"\0")
                    user, password = decoded[1].decode(), decoded[2].decode()
                else:
                    self.send("334 VXNlcm5hbWU6")
                    user = base64.b64decode(self.line()).decode()
                    self.send("334 UGFzc3dvcmQ6")
                    password = base64.b64decode(self.line()).decode()
                if user == "wrong":
                    self.send("535 5.7.8 Authentication credentials invalid")
                else:
                    self.user = user + ":" + password
                    self.send("235 2.7.0 Authentication successful")
            elif word == "MAIL":
                sender = line[line.index("<") + 1 : line.index(">")]
                recipients = []
                self.send("250 OK")
            elif word == "RCPT":
                address = line[line.index("<") + 1 : line.index(">")]
                if address.startswith("nobody@"):
                    self.send("550 5.1.1 No such user here")
                else:
                    recipients.append(address)
                    self.send("250 OK")
            elif word == "DATA":
                self.send("354 End data with <CR><LF>.<CR><LF>")
                data = []
                while True:
                    raw = self.reader.readline()
                    if not raw:
                        log({"dropped": True, "recipients": recipients})
                        return
                    if raw == b".\r\n":
                        break
                    data.append(raw.decode("utf-8", "replace"))
                text = "".join(data)
                if "REFUSE-AT-END" in text:
                    self.send("554 5.7.1 Message refused")
                    continue
                log(
                    {
                        "tls": self.encrypted,
                        "user": self.user,
                        "sender": sender,
                        "recipients": recipients,
                        "data": text,
                    }
                )
                self.send("250 OK queued as 1")
            elif word == "RSET":
                self.send("250 OK")
            elif word == "QUIT":
                self.send("221 bye")
                return
            else:
                self.send("502 command not implemented")


def handle(connection):
    try:
        if MODE == "tls":
            connection = context().wrap_socket(connection, server_side=True)
        Session(connection, MODE == "tls").serve()
    except Exception as error:  # a client that went away, a bad handshake
        log({"problem": str(error)})
    finally:
        connection.close()


listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
listener.bind(("127.0.0.1", 0))
listener.listen(16)
print(listener.getsockname()[1], flush=True)
while True:
    connection, _ = listener.accept()
    threading.Thread(target=handle, args=(connection,), daemon=True).start()
